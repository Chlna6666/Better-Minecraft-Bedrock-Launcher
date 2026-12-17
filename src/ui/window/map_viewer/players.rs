use super::editor::*;
use super::map_history::MapHistoryCapture;
use super::model::*;
use super::panels::*;
use super::prelude::*;
use std::collections::HashMap;
use std::fs;

const PLAYER_ITEM_CATALOG_LIMIT: usize = 20;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum PlayerRecordHealth {
    Complete,
    Partial,
    Stub,
    Invalid,
}

impl PlayerRecordHealth {
    pub(super) fn label(self) -> SharedString {
        match self {
            Self::Complete => t!("MapViewer.player.players.health_complete"),
            Self::Partial => t!("MapViewer.player.players.health_partial"),
            Self::Stub => t!("MapViewer.player.players.health_stub"),
            Self::Invalid => t!("MapViewer.player.players.health_invalid"),
        }
    }

    pub(super) fn localized_label(self, _i18n: &I18n) -> SharedString {
        match self {
            Self::Complete => t!("MapViewer.health_complete"),
            Self::Partial => t!("MapViewer.health_partial"),
            Self::Stub => t!("MapViewer.health_stub"),
            Self::Invalid => t!("MapViewer.health_invalid"),
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct PlayerRecordQuality {
    pub(super) health: PlayerRecordHealth,
    pub(super) score: i16,
    pub(super) trusted_server: bool,
    pub(super) has_unique_id: bool,
    pub(super) has_position: bool,
    pub(super) has_dimension: bool,
    pub(super) has_inventory: bool,
    pub(super) item_count: usize,
    pub(super) ender_item_count: usize,
}

impl PlayerRecordQuality {
    fn invalid() -> Self {
        Self {
            health: PlayerRecordHealth::Invalid,
            score: -32767,
            trusted_server: false,
            has_unique_id: false,
            has_position: false,
            has_dimension: false,
            has_inventory: false,
            item_count: 0,
            ender_item_count: 0,
        }
    }

    fn sort_bucket(&self, id: &PlayerId) -> u8 {
        if self.health == PlayerRecordHealth::Invalid {
            return 7;
        }
        if matches!(id, PlayerId::Local) {
            return 0;
        }
        if self.trusted_server {
            return 1;
        }
        match self.health {
            PlayerRecordHealth::Complete => 2,
            PlayerRecordHealth::Partial if is_server_like_player_id(id) => 3,
            PlayerRecordHealth::Partial => 4,
            PlayerRecordHealth::Stub if is_server_like_player_id(id) => 5,
            PlayerRecordHealth::Stub => 6,
            PlayerRecordHealth::Invalid => 7,
        }
    }

    fn marker_candidate(&self, id: &PlayerId) -> bool {
        self.has_position
            && self.has_dimension
            && (matches!(id, PlayerId::Local)
                || self.trusted_server
                || self.health == PlayerRecordHealth::Complete)
    }

    pub(super) fn search_text(&self) -> String {
        format!(
            "{} score:{} uid:{} pos:{} dim:{} inventory:{} items:{} ender:{}",
            self.health.label(),
            self.score,
            self.has_unique_id,
            self.has_position,
            self.has_dimension,
            self.has_inventory,
            self.item_count,
            self.ender_item_count
        )
        .to_ascii_lowercase()
    }
}

#[derive(Clone, Debug)]
struct PlayerProbe {
    position: Option<[f64; 3]>,
    dimension_id: Option<i32>,
    quality: PlayerRecordQuality,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum PlayerInventoryKind {
    Inventory,
    Armor,
    Offhand,
    EnderChest,
}

impl PlayerInventoryKind {
    pub(super) const fn nbt_key(self) -> &'static str {
        match self {
            Self::Inventory => "Inventory",
            Self::Armor => "Armor",
            Self::Offhand => "Offhand",
            Self::EnderChest => "EnderChestInventory",
        }
    }

    pub(super) fn label(self) -> SharedString {
        match self {
            Self::Inventory => t!("MapViewer.player.players.inventory"),
            Self::Armor => t!("MapViewer.player.players.armor"),
            Self::Offhand => t!("MapViewer.player.players.offhand"),
            Self::EnderChest => t!("MapViewer.player.players.ender_chest"),
        }
    }

    pub(super) fn localized_label(self, _i18n: &I18n) -> SharedString {
        match self {
            Self::Inventory => t!("MapViewer.inventory"),
            Self::Armor => t!("MapViewer.armor"),
            Self::Offhand => t!("MapViewer.offhand"),
            Self::EnderChest => t!("MapViewer.ender_chest"),
        }
    }
}

#[derive(Clone, Debug)]
pub(super) struct PlayerInventoryEntry {
    pub(super) kind: PlayerInventoryKind,
    pub(super) list_index: usize,
    pub(super) slot: Option<i32>,
    pub(super) item: bedrock_world::ItemStack,
}

#[derive(Clone, Debug)]
pub(super) struct PlayerEnchantEntry {
    pub(super) list_index: usize,
    pub(super) id: i16,
    pub(super) level: i16,
}

#[derive(Clone, Debug)]
pub(super) struct PlayerItemTexture {
    pub(super) id: SharedString,
    pub(super) label: SharedString,
    pub(super) path: Arc<Path>,
}

#[derive(Clone, Debug)]
struct PlayerRefreshMarker {
    id: PlayerId,
    label: SharedString,
    dimension: Dimension,
    x: i32,
    z: i32,
}

#[derive(Clone, Debug)]
struct PlayerRefreshResult {
    players: Vec<PlayerSummary>,
    markers: BTreeMap<Dimension, Vec<Marker>>,
}

impl View {
    pub(super) fn refresh_players(&mut self, cx: &mut Context<Self>) {
        self.ensure_player_item_catalog(cx);
        self.players.generation = self.players.generation.saturating_add(1);
        self.players.loading = true;
        self.players.error = None;
        let generation = self.players.generation;
        let world_path = self.world_path.clone();
        let query_budget = self.map_query_budget.clone();
        self.status = t!("MapViewer.player.players.loading_records");
        cx.notify();

        cx.spawn(async move |handle, cx| {
            let _query_permit = query_budget.acquire().await;
            let result = cx
                .background_spawn(async move {
                    let world = World::open(&world_path, bedrock_world::OpenOptions::default())
                        .map_err(|error| error.to_string())?;
                    let ids = world.players().map_err(|error| error.to_string())?;

                    let mut rows = Vec::with_capacity(ids.len());
                    let mut marker_records = Vec::new();
                    for id in ids {
                        let raw_label = player_id_label(&id);
                        let probe = world
                            .player(&id)
                            .map_err(|error| error.to_string())
                            .and_then(|data| {
                                let data = data.ok_or_else(|| t!("MapViewer.player.players.record_missing").to_string())?;
                                player_probe(&id, &data)
                            });

                        match probe {
                            Ok(probe) => {
                                let label = player_friendly_label(&id, true);
                                let bucket = probe.quality.sort_bucket(&id);
                                let score = probe.quality.score;
                                if probe.quality.marker_candidate(&id) {
                                    if let (Some(position), Some(dimension_id)) =
                                        (probe.position, probe.dimension_id)
                                    {
                                        if position[0].is_finite() && position[2].is_finite() {
                                            marker_records.push(PlayerRefreshMarker {
                                                id: id.clone(),
                                                label: label.clone(),
                                                dimension: Dimension::from_id(dimension_id),
                                                x: position[0]
                                                    .floor()
                                                    .clamp(f64::from(i32::MIN), f64::from(i32::MAX))
                                                    as i32,
                                                z: position[2]
                                                    .floor()
                                                    .clamp(f64::from(i32::MIN), f64::from(i32::MAX))
                                                    as i32,
                                            });
                                        }
                                    }
                                }
                                rows.push((
                                    bucket,
                                    -score,
                                    raw_label,
                                    PlayerSummary {
                                        id,
                                        label,
                                        quality: probe.quality,
                                    },
                                ));
                            }
                            Err(_) => {
                                let quality = PlayerRecordQuality::invalid();
                                rows.push((
                                    quality.sort_bucket(&id),
                                    -quality.score,
                                    raw_label.clone(),
                                    PlayerSummary {
                                        id,
                                        label: t!("MapViewer.player.players.invalid_record", id = &raw_label),
                                        quality,
                                    },
                                ));
                            }
                        }
                    }

                    rows.sort_by(|a, b| {
                        a.0.cmp(&b.0)
                            .then_with(|| a.1.cmp(&b.1))
                            .then_with(|| a.2.cmp(&b.2))
                    });
                    let players = rows.into_iter().map(|(_, _, _, player)| player).collect();
                    let mut markers: BTreeMap<Dimension, Vec<Marker>> = BTreeMap::new();
                    for marker in marker_records {
                        markers.entry(marker.dimension).or_default().push(Marker {
                            x: marker.x,
                            z: marker.z,
                            label: marker.label,
                            player_id: Some(marker.id),
                        });
                    }
                    for values in markers.values_mut() {
                        values.sort_by(|a, b| {
                            a.label
                                .as_ref()
                                .cmp(b.label.as_ref())
                                .then_with(|| a.x.cmp(&b.x))
                                .then_with(|| a.z.cmp(&b.z))
                        });
                    }
                    Ok::<_, String>(PlayerRefreshResult { players, markers })
                })
                .await;

            let Some(view) = handle.upgrade() else {
                return Ok(());
            };
            view.update(cx, move |this, cx| {
                if this.players.generation != generation {
                    return;
                }
                this.players.loading = false;
                match result {
                    Ok(result) => {
                        let selected_still_exists =
                            this.players.selected.as_ref().is_some_and(|id| {
                                result.players.iter().any(|player| &player.id == id)
                            });
                        this.players.players = result.players;
                        if !selected_still_exists {
                            this.players.selected = preferred_player_id(&this.players.players);
                        }
                        this.markers = result
                            .markers
                            .into_iter()
                            .map(|(dimension, markers)| (dimension, Arc::new(markers)))
                            .collect();
                        this.markers_generation = this.markers_generation.saturating_add(1);
                        this.last_synced_canvas_snapshot_key = None;

                        let visible_marker_count = this
                            .markers
                            .get(&this.dimension)
                            .map_or(0, |markers| markers.len());
                        this.status = t!(
                            "MapViewer.player.players.loaded_summary",
                            count = this.players.players.len(),
                            markers = visible_marker_count
                        );
                        let colors = this.theme_colors(cx);
                        this.sync_canvas_snapshot(colors, cx);
                        if this.player_workspace.open_first_after_refresh
                            && this.ui_state.active_left_panel == MapViewerLeftPanel::Players
                            && this.ui_state.left_panel_open
                        {
                            this.player_workspace.open_first_after_refresh = false;
                            if let Some(id) = preferred_player_id(&this.players.players) {
                                this.open_player_workspace(
                                    id,
                                    PlayerWorkspaceCenter::Inventory,
                                    cx,
                                );
                            }
                        } else if this.player_active() {
                            if let Some(id) = this.players.selected.clone() {
                                this.load_player_detail(id, cx);
                            }
                        }
                    }
                    Err(error) => {
                        this.players.error = Some(SharedString::from(error.clone()));
                        this.status = SharedString::from(error);
                    }
                }
                cx.notify();
            })?;
            Ok::<(), anyhow::Error>(())
        })
        .detach();
    }

    pub(super) fn load_player_detail(&mut self, id: PlayerId, cx: &mut Context<Self>) {
        self.players.generation = self.players.generation.saturating_add(1);
        // Do not expose the previous player's items under a new selection.
        if self.players.detail.as_ref().is_some_and(|detail| detail.id != id) {
            self.players.detail = None;
        }
        self.players.selected = Some(id.clone());
        if self.slime_farm_scope_mode == SlimeFarmScopeMode::SelectedPlayer {
            self.cancel_slime_farm_candidate_query();
            self.professional.slime_farm_candidates = None;
            self.professional.highlighted_slime_candidate = None;
        }
        self.players.loading = true;
        self.players.error = None;
        self.players.pending_save_confirmation = None;
        let generation = self.players.generation;
        let world_path = self.world_path.clone();
        let query_budget = self.map_query_budget.clone();
        let requested_id = id.clone();
        self.status = t!("MapViewer.player.players.loading_player", id = player_id_label(&id));
        cx.notify();

        cx.spawn(async move |handle, cx| {
            let _query_permit = query_budget.acquire().await;
            let result = cx
                .background_spawn(async move {
                    let world = World::open(&world_path, bedrock_world::OpenOptions::default())
                        .map_err(|error| error.to_string())?;
                    let data = world
                        .player(&id)
                        .map_err(|error| error.to_string())?
                        .ok_or_else(|| t!("MapViewer.player.players.record_missing").to_string())?;
                    player_detail_from_data(data).map_err(|error| error.to_string())
                })
                .await;
            let Some(view) = handle.upgrade() else {
                return Ok(());
            };
            view.update(cx, move |this, cx| {
                if this.players.generation != generation
                    || this.players.selected.as_ref() != Some(&requested_id)
                {
                    return;
                }
                this.players.loading = false;
                match result {
                    Ok(detail) => {
                        this.players.detail = Some(detail);
                        this.status = t!("MapViewer.player.players.player_loaded");
                    }
                    Err(error) => {
                        this.players.detail = None;
                        this.players.error = Some(SharedString::from(error.clone()));
                        this.status = SharedString::from(error);
                    }
                }
                if this.slime_farm_scope_mode == SlimeFarmScopeMode::SelectedPlayer {
                    this.refresh_professional_render_caches(cx);
                }
                cx.notify();
            })?;
            Ok::<(), anyhow::Error>(())
        })
        .detach();
    }

    pub(super) fn open_selected_player_in_editor(&mut self, cx: &mut Context<Self>) {
        let Some(detail) = self.players.detail.clone() else {
            self.status = t!("MapViewer.player.players.select_player_first");
            cx.notify();
            return;
        };
        self.set_professional_detail(Some(player_editor_detail(detail)), cx);
        self.open_right_nbt_panel(cx);
        self.status = t!("MapViewer.player.players.editor_opened");
        cx.notify();
    }

    pub(super) fn run_player_quick_edit(&mut self, edit: PlayerQuickEdit, cx: &mut Context<Self>) {
        let i18n = cx.global::<I18n>().clone();
        let edit_label = edit.localized_label(&i18n);
        let player_record_written = t!("MapViewer.player_record_written");
        let Some(id) = self.players.selected.clone() else {
            self.status = t!("MapViewer.select_player_record");
            cx.notify();
            return;
        };
        if self
            .players
            .pending_save_confirmation
            .as_ref()
            .is_none_or(|pending| pending != &edit)
        {
            self.players.pending_save_confirmation = Some(edit.clone());
            self.status = t!("MapViewer.confirm_edit", action = edit_label.clone());
            cx.notify();
            return;
        }
        self.players.pending_save_confirmation = None;
        self.players.saving = true;
        self.players.generation = self.players.generation.saturating_add(1);
        let generation = self.players.generation;
        let world_path = self.world_path.clone();
        let center_block = self.viewport.center_block(self.active_layout);
        let dimension = self.dimension;
        self.status = t!("MapViewer.performing_edit", action = edit_label);
        cx.notify();

        cx.spawn(async move |handle, cx| {
            let result = cx
                .background_spawn(async move {
                    let mut options = bedrock_world::OpenOptions::default();
                    options.read_only = false;
                    let world =
                        World::open(&world_path, options).map_err(|error| error.to_string())?;
                    let history_capture = capture_player_history(&world_path, &id, edit.label());
                    let mut data = world
                        .player(&id)
                        .map_err(|error| error.to_string())?
                        .ok_or_else(|| t!("MapViewer.player.players.record_missing").to_string())?;
                    apply_player_quick_edit(&mut data.nbt, &edit, center_block, dimension)?;
                    data.refresh_saved_items();
                    world
                        .save_player(&data)
                        .map_err(|error| error.to_string())?;
                    let detail = player_detail_from_data(data).map_err(|error| error.to_string());
                    match (history_capture, detail) {
                        (Ok(capture), Ok(detail)) => {
                            complete_after(capture, t!("MapViewer.player_record_written").to_string())?;
                            Ok(detail)
                        }
                        (Ok(capture), Err(error)) => {
                            let _ = complete_failed(capture, error.clone());
                            Err(error)
                        }
                        (Err(error), Ok(detail)) => {
                            tracing::warn!(%error, "map history capture failed after player edit");
                            Ok(detail)
                        }
                        (Err(history_error), Err(write_error)) => {
                            Err(t!("MapViewer.player.players.history_capture_failed", error = write_error, history = history_error)
                                .to_string())
                        }
                    }
                })
                .await;
            let Some(view) = handle.upgrade() else {
                return Ok(());
            };
            view.update(cx, move |this, cx| {
                if this.players.generation != generation {
                    return;
                }
                this.players.saving = false;
                match result {
                    Ok(detail) => {
                        this.sync_player_marker_from_detail(&detail);
                        this.players.detail = Some(detail);
                        this.status = player_record_written.clone();
                        let colors = this.theme_colors(cx);
                        this.sync_canvas_snapshot(colors, cx);
                        if this.slime_farm_scope_mode == SlimeFarmScopeMode::SelectedPlayer {
                            this.cancel_slime_farm_candidate_query();
                            this.professional.slime_farm_candidates = None;
                            this.professional.highlighted_slime_candidate = None;
                            this.refresh_professional_render_caches(cx);
                        }
                    }
                    Err(error) => {
                        this.players.error = Some(SharedString::from(error.clone()));
                        this.status = SharedString::from(error);
                    }
                }
                cx.notify();
            })?;
            Ok::<(), anyhow::Error>(())
        })
        .detach();
    }

    fn sync_player_marker_from_detail(&mut self, detail: &PlayerDetail) {
        let label = self
            .players
            .players
            .iter()
            .find(|player| player.id == detail.id)
            .map(|player| player.label.clone())
            .unwrap_or_else(|| player_friendly_label(&detail.id, true));

        for markers in self.markers.values_mut() {
            Arc::make_mut(markers).retain(|marker| marker.label != label);
        }
        if let (Some(position), Some(dimension_id)) = (detail.position, detail.dimension_id) {
            if position[0].is_finite() && position[2].is_finite() {
                Arc::make_mut(
                    self.markers
                        .entry(Dimension::from_id(dimension_id))
                        .or_default(),
                )
                .push(Marker {
                    x: position[0]
                        .floor()
                        .clamp(f64::from(i32::MIN), f64::from(i32::MAX))
                        as i32,
                    z: position[2]
                        .floor()
                        .clamp(f64::from(i32::MIN), f64::from(i32::MAX))
                        as i32,
                    label,
                    player_id: Some(detail.id.clone()),
                });
            }
        }
        self.markers.retain(|_, values| !values.is_empty());
        self.markers_generation = self.markers_generation.saturating_add(1);
        self.last_synced_canvas_snapshot_key = None;
    }

    pub(super) fn ensure_player_item_catalog(&mut self, cx: &mut Context<Self>) {
        if self.player_item_catalog_loaded || self.player_item_catalog_loading {
            return;
        }

        let Some(version) = self.version.as_ref() else { return };
        let instance_root = PathBuf::from(version.path.as_ref());
        let slot = player_item_catalog_slot(&instance_root);
        if let Some(cached) = slot.get().cloned() {
            self.player_item_catalog = cached;
            self.player_item_catalog_loaded = true;
            return;
        }

        self.player_item_catalog_loading = true;
        cx.spawn(async move |handle, cx| {
            let loaded = crate::tasks::runtime::blocking::run_io(move || {
                Arc::clone(slot.get_or_init(|| Arc::new(load_item_catalog(&instance_root))))
            })
            .await;

            handle.update(cx, move |this, cx| {
                this.player_item_catalog_loading = false;
                match loaded {
                    Ok(catalog) => {
                        this.player_item_catalog = catalog;
                        this.player_item_catalog_loaded = true;
                        cx.notify();
                    }
                    Err(error) => {
                        tracing::warn!(%error, "map viewer player item catalog load failed");
                    }
                }
            })?;
            Ok::<(), anyhow::Error>(())
        })
        .detach();
    }

    pub(super) fn player_item_texture(&self, item_name: Option<&str>) -> Option<Arc<Path>> {
        let name = item_name?.trim();
        if name.is_empty() { return None; }
        let id = normalize_item_id(name);
        self.player_item_catalog.textures.get(&id).cloned()
    }
}

/// Build once per instance in the existing background loader. The render path
/// uses a borrowed inventory snapshot and constant-time texture lookups.
#[derive(Default)]
pub(super) struct PlayerCatalog {
    textures: HashMap<String, Arc<Path>>,
    pub(super) quick: Vec<PlayerItemTexture>,
}

impl PlayerCatalog {
    fn build(catalog: BTreeMap<String, PlayerItemTexture>) -> Self {
        let common = [
            "minecraft:stone",
            "minecraft:dirt",
            "minecraft:torch",
            "minecraft:diamond",
            "minecraft:iron_ingot",
            "minecraft:gold_ingot",
            "minecraft:diamond_sword",
            "minecraft:diamond_pickaxe",
            "minecraft:bow",
            "minecraft:arrow",
            "minecraft:shield",
            "minecraft:elytra",
            "minecraft:firework_rocket",
            "minecraft:totem",
            "minecraft:enchanted_golden_apple",
            "minecraft:ender_pearl",
            "minecraft:shulker_box",
            "minecraft:water_bucket",
            "minecraft:lava_bucket",
            "minecraft:barrier",
            "minecraft:command_block",
            "minecraft:structure_block",
        ];

        let mut output = Vec::with_capacity(PLAYER_ITEM_CATALOG_LIMIT);
        let mut used = BTreeSet::new();
        for id in common {
            if let Some(entry) = catalog.get(id) {
                used.insert(entry.id.to_string());
                output.push(entry.clone());
            }
        }
        for entry in catalog.values() {
            if output.len() >= PLAYER_ITEM_CATALOG_LIMIT {
                break;
            }
            if used.insert(entry.id.to_string()) {
                output.push(entry.clone());
            }
        }

        let mut textures = HashMap::with_capacity(catalog.len());
        for (id, entry) in catalog {
            if let Some(stem) = entry.path.file_stem().and_then(|s| s.to_str()) {
                textures.entry(normalize_item_id(stem)).or_insert_with(|| entry.path.clone());
            }
            textures.entry(id).or_insert(entry.path);
        }
        Self { textures, quick: output }
    }
}

pub(super) fn capture_player_history(
    world_path: &Path,
    id: &PlayerId,
    label: impl Into<String>,
) -> Result<MapHistoryCapture, String> {
    let mut raw_keys = BTreeSet::new();
    let mut include_level_dat = false;
    if let Some(key) = id.storage_key() {
        raw_keys.insert(key.as_ref().to_vec());
    } else {
        include_level_dat = true;
    }
    capture_before(MapHistoryCaptureSpec {
        kind: MapHistoryEntryKind::PlayerEdit,
        label: label.into(),
        world_path: world_path.to_path_buf(),
        chunks: BTreeSet::new(),
        raw_keys,
        include_level_dat,
    })
    .map_err(|error| error.to_string())
}

fn is_server_like_player_id(id: &PlayerId) -> bool {
    match id {
        PlayerId::Xuid(_) => true,
        PlayerId::Unknown(value) => {
            let value = value.to_ascii_lowercase();
            value.starts_with("player_")
                || value.starts_with("server_")
                || value.contains("_server_")
        }
        PlayerId::Local | PlayerId::LegacyLevelDat => false,
    }
}

pub(super) fn player_friendly_label(id: &PlayerId, valid: bool) -> SharedString {
    if !valid {
        return t!("MapViewer.player.players.invalid_record", id = player_id_label(id));
    }
    match id {
        PlayerId::Local => t!("MapViewer.player.players.local_player"),
        PlayerId::Xuid(xuid) => t!("MapViewer.player.players.server_player", id = xuid),
        PlayerId::LegacyLevelDat => t!("MapViewer.player.players.legacy_player"),
        PlayerId::Unknown(_) if is_server_like_player_id(id) => {
            t!("MapViewer.player.players.server_record", id = player_id_label(id))
        }
        PlayerId::Unknown(_) => t!("MapViewer.player.players.other_player", id = player_id_label(id)),
    }
}

pub(super) fn preferred_player_id(players: &[PlayerSummary]) -> Option<PlayerId> {
    players
        .iter()
        .find(|player| matches!(&player.id, PlayerId::Local))
        .or_else(|| players.first())
        .map(|player| player.id.clone())
}

pub(super) fn player_id_label(id: &PlayerId) -> String {
    match id {
        PlayerId::Local => "~local_player".to_string(),
        PlayerId::Xuid(xuid) => format!("player_{xuid}"),
        PlayerId::LegacyLevelDat => "level.dat legacy player".to_string(),
        PlayerId::Unknown(value) => value.clone(),
    }
}

fn player_probe(id: &PlayerId, data: &PlayerData) -> Result<PlayerProbe, String> {
    let root = match &data.nbt {
        NbtTag::Compound(root) => root,
        _ => return Err(t!("MapViewer.player.players.nbt_root_not_compound").to_string()),
    };
    let position = nbt_vec3_f64(root.get("Pos"));
    let position = position.filter(|value| value.iter().all(|value| value.is_finite()));
    let dimension_id = root.get("DimensionId").and_then(NbtTag::as_i32);
    let has_unique_id = nbt_i64(root.get("UniqueID")).is_some();
    let has_position = position.is_some();
    let has_dimension = dimension_id.is_some();
    let has_inventory = matches!(root.get("Inventory"), Some(NbtTag::List(_)));
    let entries = player_inventory_entries(&data.nbt);
    let item_count = entries.len();
    let ender_item_count = entries
        .iter()
        .filter(|entry| entry.kind == PlayerInventoryKind::EnderChest)
        .count();
    let container_count = ["Inventory", "Armor", "Offhand", "EnderChestInventory"]
        .into_iter()
        .filter(|key| matches!(root.get(*key), Some(NbtTag::List(_))))
        .count() as i16;
    let server_like = is_server_like_player_id(id);
    let trusted_server =
        server_like && has_unique_id && has_position && has_dimension && has_inventory;
    let completeness = (if has_unique_id { 1 } else { 0 })
        + (if has_position { 1 } else { 0 })
        + (if has_dimension { 1 } else { 0 })
        + (if has_inventory { 1 } else { 0 });
    let health =
        if (matches!(id, PlayerId::Local) && has_position && has_dimension && has_inventory)
            || trusted_server
            || (has_unique_id && has_position && has_dimension && has_inventory)
        {
            PlayerRecordHealth::Complete
        } else if completeness >= 2 || (has_inventory && item_count > 0) {
            PlayerRecordHealth::Partial
        } else {
            PlayerRecordHealth::Stub
        };
    let score = (if has_unique_id { 30 } else { 0 })
        + (if has_position { 25 } else { 0 })
        + (if has_dimension { 15 } else { 0 })
        + (if has_inventory { 25 } else { 0 })
        + container_count * 2
        + i16::try_from(item_count.min(10)).unwrap_or(10)
        + if ender_item_count > 0 { 5 } else { 0 };
    Ok(PlayerProbe {
        position,
        dimension_id,
        quality: PlayerRecordQuality {
            health,
            score,
            trusted_server,
            has_unique_id,
            has_position,
            has_dimension,
            has_inventory,
            item_count,
            ender_item_count,
        },
    })
}

pub(super) fn player_detail_from_data(data: PlayerData) -> Result<PlayerDetail, String> {
    let root = match &data.nbt {
        NbtTag::Compound(root) => root,
        _ => {
            return Err(t!("MapViewer.player.players.nbt_root_not_compound").to_string());
        }
    };
    let items = player_inventory_entries(&data.nbt);
    let json = pretty_json(
        serde_json::to_value(&data.nbt)
            .map_err(|error| t!("MapViewer.player.players.nbt_to_json_failed", error = error).to_string())?,
    );
    Ok(PlayerDetail {
        id: data.id,
        unique_id: nbt_i64(root.get("UniqueID")),
        position: nbt_vec3_f64(root.get("Pos")),
        dimension_id: root.get("DimensionId").and_then(NbtTag::as_i32),
        item_count: items.len(),
        items: items.into(),
        nbt: data.nbt,
        json,
    })
}

pub(super) fn player_inventory_entries(tag: &NbtTag) -> Vec<PlayerInventoryEntry> {
    let Some(root) = nbt_compound(tag) else {
        return Vec::new();
    };
    let mut output = Vec::new();
    for kind in [
        PlayerInventoryKind::Inventory,
        PlayerInventoryKind::Armor,
        PlayerInventoryKind::Offhand,
        PlayerInventoryKind::EnderChest,
    ] {
        let Some(NbtTag::List(items)) = root.get(kind.nbt_key()) else {
            continue;
        };
        for (list_index, item) in items.iter().enumerate() {
            let Some(compound) = nbt_compound(item) else {
                continue;
            };
            let name = nbt_string_any(compound.get("Name"));
            if name.as_deref().is_none_or(|name| name.trim().is_empty()) {
                continue;
            }
            output.push(PlayerInventoryEntry {
                kind,
                list_index,
                slot: compound.get("Slot").and_then(NbtTag::as_i32).or_else(|| {
                    (kind == PlayerInventoryKind::Inventory).then_some(list_index as i32)
                }),
                item: item_stack_from_compound(compound, item),
            });
        }
    }
    output.sort_by(|a, b| {
        inventory_kind_rank(a.kind)
            .cmp(&inventory_kind_rank(b.kind))
            .then_with(|| a.slot.unwrap_or(i32::MAX).cmp(&b.slot.unwrap_or(i32::MAX)))
            .then_with(|| a.list_index.cmp(&b.list_index))
    });
    output
}

fn inventory_kind_rank(kind: PlayerInventoryKind) -> u8 {
    match kind {
        PlayerInventoryKind::Inventory => 0,
        PlayerInventoryKind::Armor => 1,
        PlayerInventoryKind::Offhand => 2,
        PlayerInventoryKind::EnderChest => 3,
    }
}

pub(super) fn item_stack_from_compound(
    compound: &indexmap::IndexMap<String, NbtTag>,
    item: &NbtTag,
) -> bedrock_world::ItemStack {
    bedrock_world::ItemStack {
        name: nbt_string_any(compound.get("Name")),
        count: compound.get("Count").and_then(NbtTag::as_i32),
        damage: compound.get("Damage").and_then(NbtTag::as_i32),
        was_picked_up: nbt_bool_any(compound.get("WasPickedUp")),
        has_block: compound.contains_key("Block"),
        has_tag: compound.contains_key("tag"),
        nbt: item.clone(),
    }
}

pub(super) fn player_item_enchantments(tag: &NbtTag) -> Vec<PlayerEnchantEntry> {
    let Some(item) = nbt_compound(tag) else {
        return Vec::new();
    };
    let Some(NbtTag::Compound(user_tag)) = item.get("tag") else {
        return Vec::new();
    };
    let Some(NbtTag::List(enchantments)) = user_tag.get("ench") else {
        return Vec::new();
    };
    enchantments
        .iter()
        .enumerate()
        .filter_map(|(list_index, value)| {
            let compound = nbt_compound(value)?;
            let id = i16::try_from(compound.get("id").and_then(NbtTag::as_i32)?).ok()?;
            let level = i16::try_from(compound.get("lvl").and_then(NbtTag::as_i32)?).ok()?;
            Some(PlayerEnchantEntry {
                list_index,
                id,
                level,
            })
        })
        .collect()
}

pub(super) fn player_item_custom_name(tag: &NbtTag) -> Option<String> {
    let item = nbt_compound(tag)?;
    let NbtTag::Compound(user_tag) = item.get("tag")? else {
        return None;
    };
    let NbtTag::Compound(display) = user_tag.get("display")? else {
        return None;
    };
    nbt_string_any(display.get("Name"))
}

pub(super) fn localized_enchant_name(i18n: &I18n, id: i16) -> SharedString {
    let key = match id {
        0 => "MapViewer.enchant_protection",
        1 => "MapViewer.enchant_fire_protection",
        2 => "MapViewer.enchant_feather_falling",
        3 => "MapViewer.enchant_blast_protection",
        4 => "MapViewer.enchant_projectile_protection",
        5 => "MapViewer.enchant_thorns",
        6 => "MapViewer.enchant_respiration",
        7 => "MapViewer.enchant_depth_strider",
        8 => "MapViewer.enchant_aqua_affinity",
        9 => "MapViewer.enchant_sharpness",
        10 => "MapViewer.enchant_smite",
        11 => "MapViewer.enchant_bane_of_arthropods",
        12 => "MapViewer.enchant_knockback",
        13 => "MapViewer.enchant_fire_aspect",
        14 => "MapViewer.enchant_looting",
        15 => "MapViewer.enchant_efficiency",
        16 => "MapViewer.enchant_silk_touch",
        17 => "MapViewer.enchant_unbreaking",
        18 => "MapViewer.enchant_fortune",
        19 => "MapViewer.enchant_power",
        20 => "MapViewer.enchant_punch",
        21 => "MapViewer.enchant_flame",
        22 => "MapViewer.enchant_infinity",
        23 => "MapViewer.enchant_luck_of_the_sea",
        24 => "MapViewer.enchant_lure",
        25 => "MapViewer.enchant_frost_walker",
        26 => "MapViewer.enchant_mending",
        27 => "MapViewer.enchant_binding_curse",
        28 => "MapViewer.enchant_vanishing_curse",
        29 => "MapViewer.enchant_impaling",
        30 => "MapViewer.enchant_riptide",
        31 => "MapViewer.enchant_loyalty",
        32 => "MapViewer.enchant_channeling",
        33 => "MapViewer.enchant_multishot",
        34 => "MapViewer.enchant_piercing",
        35 => "MapViewer.enchant_quick_charge",
        36 => "MapViewer.enchant_soul_speed",
        37 => "MapViewer.enchant_swift_sneak",
        _ => return SharedString::from(format!("Unknown enchantment {id}")),
    };
    i18n.lookup(key)
        .unwrap_or_else(|| SharedString::from(format!("Unknown enchantment {id}")))
}

pub(super) fn localized_player_friendly_label(
    _i18n: &I18n,
    id: &PlayerId,
    valid: bool,
) -> SharedString {
    if !valid {
        return t!("MapViewer.invalid_record", id = player_id_label(id));
    }
    match id {
        PlayerId::Local => t!("MapViewer.local_player"),
        PlayerId::Xuid(xuid) => {
            t!("MapViewer.server_player", id = xuid)
        }
        PlayerId::LegacyLevelDat => t!("MapViewer.legacy_player"),
        PlayerId::Unknown(_) if is_server_like_player_id(id) => {
            t!("MapViewer.server_record", id = player_id_label(id))
        }
        PlayerId::Unknown(_) => {
            t!("MapViewer.other_player", id = player_id_label(id))
        }
    }
}

pub(super) fn apply_player_quick_edit(
    tag: &mut NbtTag,
    edit: &PlayerQuickEdit,
    center_block: (i32, i32),
    dimension: Dimension,
) -> Result<(), String> {
    let root = player_root_mut(tag)?;
    match edit {
        PlayerQuickEdit::MoveToMapCenter => {
            root.insert(
                "Pos".to_string(),
                NbtTag::List(vec![
                    NbtTag::Double(f64::from(center_block.0) + 0.5),
                    NbtTag::Double(80.0),
                    NbtTag::Double(f64::from(center_block.1) + 0.5),
                ]),
            );
        }
        PlayerQuickEdit::SetDimension(target_dimension) => {
            root.insert(
                "DimensionId".to_string(),
                NbtTag::Int(target_dimension.id()),
            );
        }
        PlayerQuickEdit::ClearInventory => {
            if let Some(NbtTag::List(items)) = root.get_mut("Inventory") {
                items.clear();
            } else {
                root.insert("Inventory".to_string(), NbtTag::List(Vec::new()));
            }
        }
    }
    if !matches!(edit, PlayerQuickEdit::SetDimension(_)) {
        root.entry("DimensionId".to_string())
            .or_insert_with(|| NbtTag::Int(dimension.id()));
    }
    Ok(())
}

fn player_root_mut(tag: &mut NbtTag) -> Result<&mut indexmap::IndexMap<String, NbtTag>, String> {
    match tag {
        NbtTag::Compound(root) => Ok(root),
        _ => Err(t!("MapViewer.player.players.nbt_root_not_compound").to_string()),
    }
}

fn normalize_item_id(value: &str) -> String {
    let value = value.trim().to_ascii_lowercase();
    if value.contains(':') {
        value
    } else {
        format!("minecraft:{value}")
    }
}

type PlayerItemCatalogSlot = Arc<OnceLock<Arc<PlayerCatalog>>>;

fn player_item_catalog_slot(instance_root: &Path) -> PlayerItemCatalogSlot {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, PlayerItemCatalogSlot>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let mut cache = cache
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    Arc::clone(
        cache
            .entry(instance_root.to_path_buf())
            .or_insert_with(|| Arc::new(OnceLock::new())),
    )
}

pub(super) fn cached_item_catalog_snapshot(
    instance_root: &Path,
) -> Option<Arc<PlayerCatalog>> {
    player_item_catalog_slot(instance_root).get().cloned()
}

fn player_resource_pack_roots(instance_root: &Path) -> Vec<PathBuf> {
    let root = instance_root.join("data").join("resource_packs");
    let mut out = Vec::new();
    for name in ["vanilla", "chemistry"] {
        let p = root.join(name);
        if p.is_dir() {
            out.push(p);
        }
    }
    let mut versioned = Vec::<(String, PathBuf)>::new();
    if let Ok(entries) = fs::read_dir(&root) {
        for e in entries.flatten() {
            let p = e.path();
            if !p.is_dir() {
                continue;
            }
            let Some(name) = p.file_name().and_then(|v| v.to_str()) else {
                continue;
            };
            if name.starts_with("vanilla_") || name.starts_with("chemistry_") {
                versioned.push((name.to_ascii_lowercase(), p));
            }
        }
    }
    versioned.sort_by(|a, b| {
        let af = if a.0.starts_with("vanilla_") { 0 } else { 1 };
        let bf = if b.0.starts_with("vanilla_") { 0 } else { 1 };
        af.cmp(&bf).then_with(|| b.0.cmp(&a.0))
    });
    out.extend(versioned.into_iter().map(|(_, p)| p));
    out
}
fn add_texture(
    by_id: &mut BTreeMap<String, PlayerItemTexture>,
    pack: &Path,
    key: &str,
    texture: &str,
) {
    let path = pack.join(format!("{texture}.png"));
    if !path.is_file() {
        return;
    }
    let id = normalize_item_id(key);
    by_id
        .entry(id.clone())
        .or_insert_with(|| PlayerItemTexture {
            id: SharedString::from(id),
            label: SharedString::from(key.replace('_', " ")),
            path: Arc::<Path>::from(path.into_boxed_path()),
        });
}
fn scan_flat_textures(by_id: &mut BTreeMap<String, PlayerItemTexture>, dir: &Path) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for e in entries.flatten() {
        let path = e.path();
        if !path
            .extension()
            .and_then(|v| v.to_str())
            .is_some_and(|v| v.eq_ignore_ascii_case("png"))
        {
            continue;
        }
        let Some(stem) = path.file_stem().and_then(|v| v.to_str()).map(str::to_owned) else {
            continue;
        };
        if stem.ends_with("_0") || stem.ends_with("_1") {
            continue;
        }
        let id = normalize_item_id(&stem);
        by_id
            .entry(id.clone())
            .or_insert_with(|| PlayerItemTexture {
                id: SharedString::from(id),
                label: SharedString::from(stem.replace('_', " ")),
                path: Arc::<Path>::from(path.into_boxed_path()),
            });
    }
}
fn load_item_catalog(instance_root: &Path) -> PlayerCatalog {
    let mut by_id = BTreeMap::<String, PlayerItemTexture>::new();
    for pack in player_resource_pack_roots(instance_root) {
        let textures = pack.join("textures");
        for atlas in ["item_texture.json", "terrain_texture.json"] {
            let file = textures.join(atlas);
            if let Ok(bytes) = fs::read(file)
                && let Ok(value) = serde_json::from_slice::<serde_json::Value>(&bytes)
                && let Some(data) = value.get("texture_data").and_then(|v| v.as_object())
            {
                for (key, entry) in data {
                    if let Some(texture) = texture_reference(entry) {
                        add_texture(&mut by_id, &pack, key, texture);
                    }
                }
            }
        }
        scan_flat_textures(&mut by_id, &textures.join("items"));
        scan_flat_textures(&mut by_id, &textures.join("blocks"));
    }
    PlayerCatalog::build(by_id)
}

fn texture_reference(value: &serde_json::Value) -> Option<&str> {
    if let Some(value) = value.as_str() {
        return Some(value);
    }
    let textures = value.get("textures")?;
    if let Some(value) = textures.as_str() {
        return Some(value);
    }
    textures
        .as_array()?
        .first()
        .and_then(serde_json::Value::as_str)
}

pub(super) fn nbt_compound(tag: &NbtTag) -> Option<&indexmap::IndexMap<String, NbtTag>> {
    match tag {
        NbtTag::Compound(values) => Some(values),
        _ => None,
    }
}

pub(super) fn nbt_i64(tag: Option<&NbtTag>) -> Option<i64> {
    match tag? {
        NbtTag::Byte(value) => Some(i64::from(*value)),
        NbtTag::Short(value) => Some(i64::from(*value)),
        NbtTag::Int(value) => Some(i64::from(*value)),
        NbtTag::Long(value) => Some(*value),
        _ => None,
    }
}


pub(super) fn nbt_bool_any(tag: Option<&NbtTag>) -> Option<bool> {
    match tag? {
        NbtTag::Byte(value) => Some(*value != 0),
        NbtTag::Int(value) => Some(*value != 0),
        _ => None,
    }
}

pub(super) fn nbt_string_any(tag: Option<&NbtTag>) -> Option<String> {
    match tag? {
        NbtTag::String(value) => Some(value.clone()),
        _ => None,
    }
}

pub(super) fn nbt_vec3_f64(tag: Option<&NbtTag>) -> Option<[f64; 3]> {
    let NbtTag::List(values) = tag? else {
        return None;
    };
    if values.len() < 3 {
        return None;
    }
    Some([
        nbt_number_f64(&values[0])?,
        nbt_number_f64(&values[1])?,
        nbt_number_f64(&values[2])?,
    ])
}

pub(super) fn nbt_number_f64(tag: &NbtTag) -> Option<f64> {
    match tag {
        NbtTag::Byte(value) => Some(f64::from(*value)),
        NbtTag::Short(value) => Some(f64::from(*value)),
        NbtTag::Int(value) => Some(f64::from(*value)),
        NbtTag::Long(value) => Some(*value as f64),
        NbtTag::Float(value) => Some(f64::from(*value)),
        NbtTag::Double(value) => Some(*value),
        _ => None,
    }
}

pub(super) fn player_detail_grid(colors: &ThemeColors, detail: &PlayerDetail) -> Div {
    let row = |key: &'static str, title: SharedString, content: String| {
        let visible = super::player_workspace::stable_middle_ellipsis(&content, 27);
        let value = div().id(key).flex_1().min_w(px(0.)).text_right()
            .text_color(colors.text_primary).truncate().child(visible);
        div().flex().items_start().py(px(9.)).gap(px(9.)).border_b_1().border_color(colors.border)
            .child(div().min_w(px(56.)).text_color(colors.text_secondary).child(title))
            .child(crate::ui::components::tooltip::Tooltip::new(content).attach(value))
    };
    div().flex().flex_col().text_size(px(12.5)).line_height(px(18.))
        .child(row("player-inspector-record", t!("MapViewer.studio.identity"), player_id_label(&detail.id)))
        .child(row("player-inspector-uid", "UID".into(), detail.unique_id.map_or_else(|| "–".into(), |id| id.to_string())))
        .child(row("player-inspector-position", t!("MapViewer.studio.location"), detail.position.map_or_else(|| "–".into(),
            |[x,y,z]| format!("{x:.1}, {y:.1}, {z:.1}"))))
        .child(row("player-inspector-dimension", t!("MapViewer.dimension"), detail.dimension_id.map_or_else(|| "–".into(),
            |id| dimension_label(Dimension::from_id(id)))))
}
