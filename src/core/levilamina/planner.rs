use std::collections::{HashMap, HashSet};

use futures::future::BoxFuture;

use crate::http::proxy::clients::client;

use super::install::{LEVILAMINA_PACKAGE, MAX_RESOLVED_PACKAGES, PRELOADER_PACKAGE};
use super::installation_state::{InstalledConstraints, InstalledPackage, LegacyMetadata};
use super::lip::{
    PackageId, PackageManifest, PackageVariant, PlacementKind, go_proxy_path, parse_version,
    version_matches, legacy_role,
};

#[derive(Clone, Debug)]
pub(super) struct PendingPackage {
    pub id: PackageId,
    pub requirement: String,
    pub explicit_version: Option<String>,
    pub explicit: bool,
    pub legacy_edge: bool,
}

#[derive(Clone, Debug)]
pub(super) struct ResolvedPackage {
    pub id: PackageId,
    pub manifest: PackageManifest,
    pub variant: PackageVariant,
    pub dependencies: Vec<PackageId>,
    pub explicit: bool,
    pub disposition: PackageDisposition,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum PackageDisposition {
    Install,
    Reuse,
}

const MAX_RESOLUTION_ATTEMPTS: usize = 512;
const MAX_PENDING_REQUIREMENTS: usize = 4096;

pub(super) async fn resolve_packages(
    roots: Vec<PendingPackage>,
    game_version: &str,
    installed_packages: &[InstalledPackage],
    retained: &[InstalledConstraints],
    legacy: &[InstalledPackage],
    pinned_loader: Option<&str>,
) -> Result<(Vec<ResolvedPackage>, Vec<LegacyMetadata>), String> {
    let support = super::support::database().await?;
    let mut manifests: HashMap<(String, String), Option<PackageManifest>> = HashMap::new();
    let mut constraints = retained.to_vec();
    let mut metadata = Vec::new();
    let mut root_ids = roots.iter().map(|root| root.id.clone()).collect::<Vec<_>>();
    root_ids.iter_mut().for_each(normalize_loader_id);
    for installed in legacy {
        let mut id = installed.id.clone();
        normalize_loader_id(&mut id);
        if root_ids.contains(&id) {
            // The explicitly replaced root is resolved from its new release.
            continue;
        }
        let key = (id.path.to_ascii_lowercase(), installed.version.clone());
        let manifest = match manifests.get(&key) {
            Some(manifest) => manifest.clone(),
            None => {
                let manifest = fetch_manifest(&id.path, &installed.version).await?;
                manifests.insert(key, manifest.clone());
                manifest
            }
        }.ok_or_else(|| format!("无法补全历史包 {}@{} 的依赖清单", id.display(), installed.version))?;
        let request = PendingPackage {
            id: id.clone(),
            requirement: installed.version.clone(),
            explicit_version: Some(installed.version.clone()),
            explicit: true,
            legacy_edge: false,
        };
        let variant = select_variant(&manifest, &request)?;
        let entry = LegacyMetadata {
            id: installed.id.clone(),
            version: installed.version.clone(),
            dependencies: variant.dependencies,
            preserve: variant.preserve_files,
            manifest_format: manifest.format_version,
            manifest_label: variant.label,
        };
        if let Some(record) = constraints.iter_mut().find(|record| record.owner == entry.id) {
            if record.manifest_format.is_none() {
                record.manifest_format = Some(entry.manifest_format);
            }
        } else {
            constraints.push(entry.constraints()?);
        }
        metadata.push(entry);
    }
    let mut solver = Solver {
        game_version,
        installed: installed_packages,
        retained: &constraints,
        pinned_loader,
        support: &support,
        manifests,
        tags: HashMap::new(),
        proxy_versions: HashMap::new(),
        attempts: 0,
        conflict: String::new(),
    };
    let packages = solver.search(roots, Vec::new()).await?
        .ok_or_else(|| format!("Lip 依赖无法求解: {}", solver.conflict))?;
    Ok((packages, metadata))
}

/// Operation-local caches are dropped when the install plan is complete.
/// No persistent cache of mutable Git tags and no list-page request fanout.
struct Solver<'a> {
    game_version: &'a str,
    installed: &'a [InstalledPackage],
    retained: &'a [InstalledConstraints],
    pinned_loader: Option<&'a str>,
    support: &'a super::support::Database,
    manifests: HashMap<(String, String), Option<PackageManifest>>,
    tags: HashMap<String, Vec<String>>,
    proxy_versions: HashMap<String, Vec<String>>,
    attempts: usize,
    conflict: String,
}

impl Solver<'_> {
    fn search<'a>(
        &'a mut self,
        mut pending: Vec<PendingPackage>,
        mut resolved: Vec<ResolvedPackage>,
    ) -> BoxFuture<'a, Result<Option<Vec<ResolvedPackage>>, String>> {
        Box::pin(async move {
            // Consume already assigned requirements iteratively, avoiding a
            // recursive frame for every edge in a diamond dependency graph.
            let package = loop {
                // Resolve selected versions before the dependency edges they introduce.
                let package = match pending.iter().rposition(|package| package.explicit) {
                    Some(index) => Some(pending.remove(index)),
                    None => pending.pop(),
                };
                let Some(mut package) = package else {
                    if let Err(conflict) = bind_dependencies(&mut resolved) {
                        self.conflict = conflict;
                        return Ok(None);
                    }
                    if let Some(conflict) = retained_conflict(self.retained, &resolved) {
                        self.conflict = conflict;
                        return Ok(None);
                    }
                    return Ok(Some(resolved));
                };
                normalize_loader_id(&mut package.id);
                if is_ignored_dependency(&package.id.path) {
                    continue;
                }
                if let Some(existing) = resolved.iter_mut().find(|item| edge_matches(&package.id, package.legacy_edge, &item.id, item.manifest.format_version)) {
                    if !accepts(&package, &existing.manifest.version) {
                        self.conflict = format!("{}: {} 不满足 {}", package.id.display(), existing.manifest.version, package.requirement);
                        return Ok(None);
                    }
                    existing.explicit |= package.explicit;
                    if package.explicit && existing.disposition == PackageDisposition::Reuse {
                        // Never promote a metadata-only candidate to an asset installation.
                        return Err("Lip 复用依赖不能直接转换为显式安装".to_string());
                    }
                    continue;
                }
                break package;
            };
            if resolved.len() >= MAX_RESOLVED_PACKAGES || pending.len() > MAX_PENDING_REQUIREMENTS {
                return Err("Lip 依赖图超过安全上限".to_string());
            }
            let mut requirements = vec![package.clone()];
            let mut remaining = Vec::with_capacity(pending.len());
            for mut other in pending {
                normalize_loader_id(&mut other.id);
                if other.id == package.id && other.legacy_edge == package.legacy_edge {
                    requirements.push(other);
                } else {
                    remaining.push(other);
                }
            }
            let loader = package.id.path.eq_ignore_ascii_case(LEVILAMINA_PACKAGE);
            let pin = if loader { self.pinned_loader } else { None };
            let matches = |version: &str| pin.is_none_or(|pinned| pinned == version)
                && requirements.iter().all(|req| accepts(req, version));
            let explicit = requirements.iter().any(|req| req.explicit);
            let mut tried = HashSet::new();
            let mut preferred = Vec::new();
            if let Some(pinned) = pin {
                preferred.push(pinned.to_owned());
            } else if let Some(exact) = requirements.iter().find_map(exact_version) {
                preferred.push(exact.to_owned());
            } else if !explicit {
                preferred.extend(self.installed.iter()
                    .filter(|installed| self.installed_matches(&package, installed) && matches(&installed.version))
                    .map(|installed| installed.version.clone()));
            }
            // Installed or exact candidates are attempted before any version
            // enumeration; only backtracking requests a broader candidate list.
            for source in 0..3 {
                let mut candidates = match source {
                    0 => std::mem::take(&mut preferred),
                    _ if pin.is_some() || requirements.iter().any(|req| exact_version(req).is_some()) => break,
                    1 if loader => self.support.loader_versions(self.game_version),
                    2 if loader => break,
                    1 => self.versions(&package.id.path, false).await?,
                    _ => self.versions(&package.id.path, true).await?,
                };
                candidates.sort_by(|a, b| parse_version(b).cmp(&parse_version(a)).then_with(|| b.cmp(a)));
                for version in candidates {
                    if !tried.insert(version.clone()) || !matches(&version)
                        || (loader && !self.support.supports_loader(self.game_version, &version))
                    {
                        continue;
                    }
                    self.attempts += 1;
                    if self.attempts > MAX_RESOLUTION_ATTEMPTS {
                        return Err("Lip 依赖回溯超过安全上限".to_string());
                    }
                    let installed = (!explicit).then(|| self.installed.iter().find(|installed| {
                        self.installed_matches(&package, installed) && installed.version == version
                    })).flatten().cloned();
                    let reused = installed.is_some();
                    // A complete lock record already contains the selected
                    // variant's dependency graph. Do not fetch its release
                    // manifest merely to reuse files that are present.
                    let (manifest, mut variant, selected_id) = if let Some((installed, (format, variant))) = installed.as_ref()
                        .and_then(|installed| self.recorded_variant(&installed.id).map(|record| (installed, record)))
                    {
                        let manifest = PackageManifest {
                            // Internal identity only; never sent to the asset
                            // installer or serialized as a release manifest.
                            format_version: format,
                            format_uuid: String::new(),
                            source_commit: None,
                            tooth: package.id.path.clone(),
                            version: version.clone(),
                            info: Default::default(),
                            variants: Vec::new(),
                        };
                        (manifest, variant, installed.id.clone())
                    } else {
                        let Some(manifest) = self.manifest(&package.id.path, &version).await? else {
                            self.conflict = format!("{}@{version} 不存在 Lip 清单", package.id.display());
                            continue;
                        };
                        let variant = match select_variant(&manifest, &package) {
                            Ok(variant) => variant,
                            Err(error) => {
                                self.conflict = error;
                                continue;
                            }
                        };
                        let mut selected_id = package.id.clone();
                        if package.legacy_edge && manifest.format_version == 4 && !loader {
                            selected_id.variant.clone_from(&variant.label);
                        }
                        (manifest, variant, selected_id)
                    };
                    if resolved.iter().any(|item| item.id == selected_id
                        || role_clash(&item.id, item.manifest.format_version, &selected_id, manifest.format_version))
                    {
                        self.conflict = format!("Lip 客户端角色构建冲突: {}", selected_id.display());
                        continue;
                    }
                    if package.id.path.eq_ignore_ascii_case(PRELOADER_PACKAGE) {
                        redirect_preloader(&mut variant);
                    }
                    let mut dependencies = Vec::with_capacity(variant.dependencies.len());
                    let mut next = remaining.clone();
                    let mut entries = variant.dependencies.iter().collect::<Vec<_>>();
                    entries.sort_unstable_by(|(a, _), (b, _)| a.cmp(b));
                    for (raw, requirement) in entries {
                        let mut id = PackageId::parse(raw)?;
                        if is_ignored_dependency(&id.path) {
                            continue;
                        }
                        normalize_loader_id(&mut id);
                        next.push(PendingPackage {
                            id: id.clone(),
                            requirement: requirement.clone(),
                            explicit_version: None,
                            explicit: false,
                            legacy_edge: manifest.format_version == 3 && legacy_role(&id.variant).is_some(),
                        });
                        dependencies.push(id);
                    }
                    let mut branch = resolved.clone();
                    branch.push(ResolvedPackage {
                        id: selected_id,
                        manifest,
                        variant,
                        dependencies,
                        explicit,
                        disposition: if reused { PackageDisposition::Reuse } else { PackageDisposition::Install },
                    });
                    if let Some(solution) = self.search(next, branch).await? {
                        return Ok(Some(solution));
                    }
                }
            }
            if let Some(pinned) = pin {
                self.conflict = format!("已安装 LeviLamina {pinned} 无法满足依赖约束或其依赖图冲突；请单独调整加载器版本");
            } else if self.conflict.is_empty() {
                self.conflict = format!("{}: {}", package.id.display(), requirements.iter().map(|req| req.requirement.as_str()).collect::<Vec<_>>().join(" AND "));
            }
            Ok(None)
        })
    }

    fn installed_matches(&self, request: &PendingPackage, installed: &InstalledPackage) -> bool {
        let format = self.retained.iter().find(|record| record.owner == installed.id)
            .and_then(|record| record.manifest_format).unwrap_or(0);
        edge_matches(&request.id, request.legacy_edge, &installed.id, format)
    }

    fn recorded_variant(&self, id: &PackageId) -> Option<(u32, PackageVariant)> {
        let record = self.retained.iter().find(|record| &record.owner == id)?;
        Some((record.manifest_format.unwrap_or(0), PackageVariant {
            label: id.variant.clone(),
            platform: "win-x64".into(),
            dependencies: record.requirements.iter()
                .map(|(dependency, range)| (dependency.display(), range.clone()))
                .collect(),
            ..Default::default()
        }))
    }

    async fn manifest(&mut self, path: &str, version: &str) -> Result<Option<PackageManifest>, String> {
        let key = (path.to_ascii_lowercase(), version.to_owned());
        if let Some(manifest) = self.manifests.get(&key) {
            return Ok(manifest.clone());
        }
        let manifest = fetch_manifest(path, version).await?;
        self.manifests.insert(key, manifest.clone());
        Ok(manifest)
    }

    async fn versions(&mut self, path: &str, proxy: bool) -> Result<Vec<String>, String> {
        let key = path.to_ascii_lowercase();
        let cache = if proxy { &mut self.proxy_versions } else { &mut self.tags };
        if let Some(versions) = cache.get(&key) {
            return Ok(versions.clone());
        }
        let versions = if proxy {
            fetch_proxy_versions(path).await?
        } else {
            let repo = github_repository(path)?;
            match fetch_text(&format!("https://github.com/{repo}/tags.atom")).await {
                Ok(body) => parse_github_tags(&body).unwrap_or_default(),
                Err(_) => Vec::new(),
            }
        };
        cache.insert(key, versions.clone());
        Ok(versions)
    }
}

// Existing packages outside the update plan retain their known constraints.
// A candidate that would break one is rejected, allowing the solver to try
// another version rather than silently invalidating installed mods.
fn retained_conflict(retained: &[InstalledConstraints], resolved: &[ResolvedPackage]) -> Option<String> {
    for package in retained {
        let mut owner = package.owner.clone();
        normalize_loader_id(&mut owner);
        if resolved.iter().any(|candidate| candidate.id == owner) {
            continue;
        }
        for (dependency, requirement) in &package.requirements {
            let mut dependency = dependency.clone();
            normalize_loader_id(&mut dependency);
            if let Some(candidate) = resolved.iter().find(|candidate| {
                edge_matches(&dependency, package.manifest_format == Some(3), &candidate.id, candidate.manifest.format_version)
            })
                && !version_matches(&candidate.manifest.version, requirement)
            {
                return Some(format!(
                    "已安装包 {} 要求 {} {}，候选版本为 {}",
                    owner.display(), dependency.display(), requirement, candidate.manifest.version
                ));
            }
        }
    }
    None
}

fn accepts(package: &PendingPackage, version: &str) -> bool {
    package.explicit_version.as_deref().is_none_or(|exact| exact == version)
        && version_matches(version, &package.requirement)
}

fn exact_version(package: &PendingPackage) -> Option<&str> {
    package.explicit_version.as_deref().or_else(|| {
        semver::Version::parse(&package.requirement).ok().map(|_| package.requirement.as_str())
    })
}

fn select_variant(manifest: &PackageManifest, package: &PendingPackage) -> Result<PackageVariant, String> {
    let label = if manifest.format_version == 4
        && package.id.path.eq_ignore_ascii_case(LEVILAMINA_PACKAGE)
        && package.id.variant == "client"
    {
        ""
    } else if manifest.format_version == 4 && package.legacy_edge {
        legacy_role(&package.id.variant).unwrap_or(&package.id.variant)
    } else {
        &package.id.variant
    };
    manifest.select_variant(label).or_else(|error| {
        if manifest.format_version == 3 && package.explicit && package.id.variant == "client"
            && !package.id.path.eq_ignore_ascii_case(LEVILAMINA_PACKAGE)
        {
            manifest.select_variant("")
        } else {
            Err(error)
        }
    })
}

/// Only an edge originating from tooth.json can strip its role label.
pub(super) fn edge_matches(request: &PackageId, legacy: bool, candidate: &PackageId, format: u32) -> bool {
    if !request.path.eq_ignore_ascii_case(&candidate.path) {
        return false;
    }
    if request.path.eq_ignore_ascii_case(LEVILAMINA_PACKAGE) {
        return request == candidate;
    }
    if legacy && let Some(label) = legacy_role(&request.variant) {
        return match format {
            3 => request.variant == candidate.variant,
            4 => label == candidate.variant,
            _ => false,
        };
    }
    request == candidate
}

pub(super) fn role_clash(a: &PackageId, a_format: u32, b: &PackageId, b_format: u32) -> bool {
    a.path.eq_ignore_ascii_case(&b.path) && match (a_format, b_format) {
        (3, 4) => legacy_role(&a.variant) == Some(b.variant.as_str()),
        (4, 3) => legacy_role(&b.variant) == Some(a.variant.as_str()),
        _ => false,
    }
}

/// Bind raw manifest edges to actual resolved identities before ordering.
fn bind_dependencies(packages: &mut [ResolvedPackage]) -> Result<(), String> {
    let mut bindings = Vec::with_capacity(packages.len());
    for package in packages.iter() {
        let mut deps = Vec::with_capacity(package.variant.dependencies.len());
        for (raw, range) in &package.variant.dependencies {
            let mut id = PackageId::parse(raw)?;
            if is_ignored_dependency(&id.path) {
                continue;
            }
            normalize_loader_id(&mut id);
            let mut candidates = packages.iter().filter(|candidate| {
                edge_matches(&id, package.manifest.format_version == 3, &candidate.id, candidate.manifest.format_version)
                    && version_matches(&candidate.manifest.version, range)
            });
            let candidate = candidates.next().ok_or_else(|| format!("Lip 依赖未绑定: {}", id.display()))?;
            if candidates.next().is_some() {
                return Err(format!("Lip 依赖身份不唯一: {}", id.display()));
            }
            deps.push(candidate.id.clone());
        }
        deps.sort_by_cached_key(PackageId::display);
        deps.dedup();
        bindings.push(deps);
    }
    for (package, deps) in packages.iter_mut().zip(bindings) {
        package.dependencies = deps;
    }
    installation_order(packages)?;
    Ok(())
}

// The BMCBL lock uses the legacy client identity for the loader across both formats.
fn normalize_loader_id(id: &mut PackageId) {
    if id.path.eq_ignore_ascii_case(LEVILAMINA_PACKAGE) && id.variant.is_empty() {
        id.variant = "client".to_string();
    }
}

async fn fetch_proxy_versions(package_path: &str) -> Result<Vec<String>, String> {
    github_repository(package_path)?;
    let url = format!(
        "https://proxy.golang.org/{}/@v/list",
        go_proxy_path(package_path)
    );
    let body = fetch_text(&url).await?;
    Ok(body
        .lines()
        .map(str::trim)
        .filter(|line| line.starts_with('v'))
        .map(|line| {
            line.trim_start_matches('v')
                .trim_end_matches("+incompatible")
                .to_string()
        })
        .collect())
}

fn parse_github_tags(body: &str) -> Result<Vec<String>, String> {
    let feed = xmltree::Element::parse(body.as_bytes())
        .map_err(|error| format!("解析 GitHub 标签失败: {error}"))?;
    Ok(feed
        .children
        .iter()
        .filter_map(xmltree::XMLNode::as_element)
        .filter(|entry| entry.name == "entry")
        .filter_map(|entry| entry.get_child("title"))
        .filter_map(xmltree::Element::get_text)
        .filter_map(|title| title.strip_prefix('v').map(str::to_string))
        .collect())
}

async fn fetch_manifest(package_path: &str, version: &str) -> Result<Option<PackageManifest>, String> {
    let repository = github_repository(package_path)?;
    if semver::Version::parse(version).is_err() {
        return Err(format!("无效 Lip 包版本: {version}"));
    }
    let Some(commit) = resolve_commit(repository, version).await? else {
        return Ok(None);
    };
    let base = format!("https://raw.githubusercontent.com/{repository}/{commit}");
    let mut manifest = if let Some(body) = fetch_manifest_text(&format!("{base}/lip.toml")).await? {
        super::lip::parse_toml(&body)?
    } else if let Some(body) = fetch_manifest_text(&format!("{base}/tooth.json")).await? {
        let manifest: PackageManifest = serde_json::from_str(&body)
            .map_err(|error| format!("解析 Lip 清单失败 {package_path}@{version}: {error}"))?;
        if manifest.format_version != 3 {
            return Err("tooth.json 必须使用 Lip 格式 3".to_string());
        }
        manifest
    } else {
        return Ok(None);
    };
    manifest.validate()?;
    if !manifest.tooth.eq_ignore_ascii_case(package_path) || manifest.version != version {
        return Err(format!("Lip 清单身份或版本不匹配: {package_path}@{version}"));
    }
    manifest.source_commit = Some(commit);
    Ok(Some(manifest))
}

/// Resolve the tag once per fetched release. GitHub's commits endpoint
/// dereferences annotated tags as well as lightweight tags. Never send a
/// configured personal token to file mirrors.
async fn resolve_commit(repository: &str, version: &str) -> Result<Option<String>, String> {
    #[derive(serde::Deserialize)]
    struct Commit {
        sha: String,
    }
    let url = format!("https://api.github.com/repos/{repository}/commits/v{version}");
    let client = client().map_err(|error| error.to_string())?;
    let response = crate::github::api_request(&client, &url)
        .header(reqwest::header::ACCEPT, "application/vnd.github+json")
        .send().await.map_err(|error| format!("解析 Lip Git Commit 失败: {error}"))?;
    if response.status() == reqwest::StatusCode::NOT_FOUND {
        return Ok(None);
    }
    let commit = response.error_for_status()
        .map_err(|error| format!("解析 Lip Git Commit 失败 {repository}@{version}: {error}"))?
        .json::<Commit>().await.map_err(|error| error.to_string())?;
    if !valid_commit(&commit.sha) {
        return Err(format!("无效 Lip Git Commit: {repository}@{version}"));
    }
    Ok(Some(commit.sha.to_ascii_lowercase()))
}

fn valid_commit(sha: &str) -> bool {
    sha.len() == 40 && sha.bytes().all(|byte| byte.is_ascii_hexdigit())
}

async fn fetch_manifest_text(url: &str) -> Result<Option<String>, String> {
    let client = client().map_err(|error| error.to_string())?;
    let mut errors = Vec::new();
    for candidate in crate::github::configured_download_urls(url)? {
        match client.get(&candidate).send().await {
            Ok(response) if response.status().is_success() => {
                return response.text().await.map(Some).map_err(|error| error.to_string());
            }
            Ok(response) if candidate == url && response.status() == reqwest::StatusCode::NOT_FOUND => {
                // A mirror miss, timeout or malformed response is not proof
                // that a release lacks a manifest.
                return Ok(None);
            }
            Ok(response) => errors.push(format!("{candidate}: {}", response.status())),
            Err(error) => errors.push(format!("{candidate}: {error}")),
        }
    }
    Err(format!("获取 Lip 清单失败: {}", errors.join("; ")))
}

async fn fetch_text(url: &str) -> Result<String, String> {
    let client = client().map_err(|error| error.to_string())?;
    crate::github::get(&client, url)
        .await
        .map_err(|error| format!("Lip 请求失败 {url}: {error}"))?
        .text()
        .await
        .map_err(|error| format!("读取 Lip 响应失败 {url}: {error}"))
}

pub(super) fn installation_order(
    packages: &[ResolvedPackage],
) -> Result<Vec<&ResolvedPackage>, String> {
    let mut installed = HashSet::<PackageId>::new();
    let mut ordered = Vec::with_capacity(packages.len());
    while ordered.len() < packages.len() {
        let Some(package) = packages.iter().find(|package| {
            !installed.contains(&package.id)
                && package.dependencies.iter().all(|dependency| {
                    installed.contains(dependency)
                        || !packages.iter().any(|candidate| &candidate.id == dependency)
                })
        }) else {
            return Err("Lip 依赖图包含循环".to_string());
        };
        installed.insert(package.id.clone());
        ordered.push(package);
    }
    Ok(ordered)
}

pub(super) fn redirect_preloader(variant: &mut PackageVariant) {
    for asset in &mut variant.assets {
        for placement in &mut asset.placements {
            if placement.kind == PlacementKind::File && placement.src.ends_with("PreLoader.dll") {
                placement.destination = "mods/PreLoader/PreLoader.dll".to_string();
            }
        }
    }
}

pub(super) fn github_repository(package_path: &str) -> Result<&str, String> {
    package_path
        .strip_prefix("github.com/")
        .filter(|repository| {
            let parts = repository.split('/').collect::<Vec<_>>();
            parts.len() == 2 && parts.iter().all(|part| {
                !part.is_empty() && *part != "." && *part != ".."
                    && part.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
            })
        })
        .ok_or_else(|| format!("当前仅支持 GitHub Lip 包: {package_path}"))
}

pub(super) fn is_ignored_dependency(package_path: &str) -> bool {
    package_path.eq_ignore_ascii_case("github.com/LiteLDev/PeEditor")
        || package_path.eq_ignore_ascii_case("github.com/LiteLDev/bds")
}

#[cfg(test)]
#[path = "planner_tests.rs"]
mod tests;
