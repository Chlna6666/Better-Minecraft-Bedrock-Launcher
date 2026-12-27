use super::*;
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::TcpListener,
    thread,
    time::Duration,
};

fn scope(dir: &Path) -> Scope {
    Scope::new("26.40", &dir.display().to_string(), Some("sample"))
}

pub(super) fn sample(root: &Path) -> PathBuf {
    let dir = root.join("minecraftWorlds").join("Example");
    fs::create_dir_all(dir.parent().unwrap()).unwrap();
    bedrock_world::FlatWorldPlan::parse(12, 8, "bedrock*1,dirt*2,grass_block*1")
        .unwrap()
        .create_new(&dir, bedrock_world::CreateOptions::new("Cloud Test", -123))
        .unwrap();
    dir
}

fn auth() -> Credentials {
    Credentials {
        username: "sample".into(),
        password: Zeroizing::new("test-only".into()),
    }
}

#[test]
fn round_trip_generated_96_chunk_world_into_existing_import_preview() {
    let root = tempfile::tempdir().unwrap();
    let s = scope(root.path());
    let world = sample(root.path());
    let store_dir = tempfile::tempdir().unwrap();
    let target = tempfile::tempdir().unwrap();
    let store = Connection::folder(store_dir.path().to_owned());
    let meta = fs::read(world.join("level.dat")).unwrap();
    let zip = archive::package_checked(&world, || Ok(())).unwrap();
    let entry = s.publish(&store, zip, "Cloud Test").unwrap();
    assert_eq!(s.history(&store).unwrap(), [entry.clone()]);
    let path = s.save_copy(&store, &entry, target.path()).unwrap();
    assert_eq!(path.extension().unwrap(), "mcworld");
    let preview = crate::core::minecraft::import::inspect_archive(&path, Some("zh-CN")).unwrap();
    assert_eq!(preview.kind, "Import.minecraftWorlds");
    assert!(preview.valid, "{:?}", preview.invalid_reason);
    let mut zip = zip::ZipArchive::new(fs::File::open(&path).unwrap()).unwrap();
    let mut copy = vec![];
    zip.by_name("level.dat")
        .unwrap()
        .read_to_end(&mut copy)
        .unwrap();
    assert_eq!(meta, copy);
    assert_eq!(fs::read(world.join("level.dat")).unwrap(), meta);
    let original = fs::read(&path).unwrap();
    assert_eq!(
        s.save_copy(&store, &entry, target.path()),
        Err(Failure::AlreadyExists)
    );
    assert_eq!(fs::read(&path).unwrap(), original);
    let again = s
        .publish(
            &store,
            archive::package_checked(&world, || Ok(())).unwrap(),
            "Cloud Test",
        )
        .unwrap();
    assert_ne!(again.filename, entry.filename);
    assert_eq!(s.history(&store).unwrap().len(), 2);
    assert_eq!(
        s.save_copy(&store, &again, &world),
        Err(Failure::UnsafePath)
    );
}

#[test]
fn snapshots_cannot_cross_player_or_instance() {
    let a = Scope::new("main", "C:/main", Some("player"));
    let row = a.snapshot("床边 世界", "a".repeat(64));
    assert_eq!(a.parse(&row.filename), Some(row.clone()));
    assert!(
        Scope::new("main", "D:/main", Some("player"))
            .parse(&row.filename)
            .is_some()
    );
    for other in [
        Scope::new("alt", "C:/alt", Some("player")),
        Scope::new("main", "C:/main", Some("other")),
    ] {
        assert!(other.parse(&row.filename).is_none());
        assert!(a != other);
    }
    assert!(!row.filename.contains("player"));
    for name in [
        "中文例子/测试:bad",
        "very long full world name that will not fit under the limit",
        "../..",
        "NUL",
        "🧪",
    ] {
        let e = a.snapshot(name, "a".repeat(64));
        assert!(e.filename.len() <= 255 && Path::new(&e.copy_name()).components().count() == 1);
        assert!(a.parse(&format!("../{}", e.filename)).is_none());
        assert!(
            a.parse(&e.filename.replace(".mcworld", "/sub.mcworld"))
                .is_none()
        );
    }
}

#[test]
fn refuses_busy_or_mutating_world_without_touching_source() {
    let root = tempfile::tempdir().unwrap();
    let world = sample(root.path());
    assert!(matches!(
        archive::package_checked(&world, || Err(Failure::Busy)),
        Err(Failure::Busy)
    ));
    let lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(world.join("db/LOCK"))
        .unwrap();
    lock.try_lock().unwrap();
    assert!(matches!(
        archive::package_checked(&world, || Ok(())),
        Err(Failure::Busy)
    ));
    drop(lock);
    let opened = std::cell::Cell::new(false);
    let snapshot = archive::package_checked(&world, || {
        if opened.replace(true) {
            fs::write(world.join("changed.txt"), "more")?;
        }
        Ok(())
    });
    assert!(matches!(snapshot, Err(Failure::Changed)));
}

#[test]
fn rejects_hardlinked_file_in_world() {
    let root = tempfile::tempdir().unwrap();
    let world = sample(root.path());
    let source = root.path().join("not-part-of-the-world.txt");
    fs::write(&source, "excluded").unwrap();
    fs::hard_link(source, world.join("outside.txt")).unwrap();
    assert!(matches!(
        archive::package_checked(&world, || Ok(())),
        Err(Failure::UnsafePath)
    ));
}

#[test]
fn altered_snapshot_is_never_published_to_download_directory() {
    let root = tempfile::tempdir().unwrap();
    let s = scope(root.path());
    let dest = tempfile::tempdir().unwrap();
    let row = s.snapshot("test", "b".repeat(64));
    fs::write(root.path().join(&row.filename), b"truncated").unwrap();
    let conn = Connection::folder(root.path().to_owned());
    assert_eq!(
        s.save_copy(&conn, &row, dest.path()),
        Err(Failure::Integrity)
    );
    assert_eq!(fs::read_dir(dest.path()).unwrap().count(), 0);
}

fn crafted(name: &str, symlink: bool) -> NamedTempFile {
    let mut archive = NamedTempFile::new().unwrap();
    let mut writer = zip::ZipWriter::new(archive.as_file_mut());
    let options = zip::write::SimpleFileOptions::default();
    if symlink {
        writer.add_symlink(name, "../external", options).unwrap();
    } else {
        writer.start_file(name, options).unwrap();
        writer.write_all(b"data").unwrap();
    }
    writer.finish().unwrap().rewind().unwrap();
    archive
}

#[test]
fn hostile_zip_members_are_rejected_even_with_matching_hash() {
    let root = tempfile::tempdir().unwrap();
    let dest = tempfile::tempdir().unwrap();
    let s = scope(root.path());
    let store = Connection::folder(root.path().to_owned());
    for (name, symlink) in [
        ("../outside", false),
        ("db/../../outside", false),
        ("db\\..\\outside", false),
        ("C:/escape", false),
        ("NUL.bin", false),
        ("db/data:ads", false),
        ("db/linked", true),
    ] {
        let zip = crafted(name, symlink);
        let row = s.publish(&store, zip, "Test").unwrap();
        assert_eq!(
            s.save_copy(&store, &row, dest.path()),
            Err(Failure::UnsafePath),
            "{name}"
        );
    }
    assert_eq!(fs::read_dir(dest.path()).unwrap().count(), 0);
}

#[test]
fn endpoints_must_be_direct_https_folders() {
    for raw in [
        "http://localhost/dav",
        "file:///tmp",
        "https://u:p@example.invalid/",
        "https://example.invalid/?secret=x",
        "https://example.invalid/#bad",
        "\\\\machine\\share",
        "https://example.invalid/\n",
    ] {
        assert!(Connection::endpoint(raw).is_err());
    }
    assert_eq!(
        Connection::endpoint("https://example.invalid/cloud").unwrap(),
        "https://example.invalid/cloud/"
    );
    assert_eq!(
        Connection::endpoint("https://example.invalid/我的备份/").unwrap(),
        "https://example.invalid/%E6%88%91%E7%9A%84%E5%A4%87%E4%BB%BD/"
    );
}

struct Request {
    headers: String,
    bytes: Vec<u8>,
}

fn server(status: &'static str, body: Vec<u8>) -> (u16, thread::JoinHandle<Request>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    let join = thread::spawn(move || {
        let (mut socket, _) = listener.accept().unwrap();
        socket
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut read = BufReader::new(&mut socket);
        let mut headers = String::new();
        loop {
            let mut line = String::new();
            assert!(read.read_line(&mut line).unwrap() != 0);
            if line == "\r\n" {
                break;
            }
            headers.push_str(&line);
        }
        let len = headers
            .lines()
            .find_map(|line| {
                line.to_ascii_lowercase()
                    .strip_prefix("content-length: ")?
                    .parse()
                    .ok()
            })
            .unwrap_or(0);
        let mut bytes = vec![0; len];
        read.read_exact(&mut bytes).unwrap();
        write!(
            socket,
            "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        )
        .unwrap();
        socket.write_all(&body).unwrap();
        Request { headers, bytes }
    });
    (port, join)
}

#[test]
fn loopback_webdav_put_list_get_checks_wire_and_world_bytes() {
    let root = tempfile::tempdir().unwrap();
    let s = scope(root.path());
    let auth = auth();
    let mut zip = archive::package_checked(&sample(root.path()), || Ok(())).unwrap();
    let row = s.snapshot("Test", archive::digest(zip.as_file_mut()).unwrap());
    let (port, req) = server("201 Created", vec![]);
    webdav::Client::loopback(port, &auth)
        .put(&row.filename, zip.reopen().unwrap())
        .unwrap();
    let sent = req.join().unwrap();
    assert!(
        sent.headers
            .starts_with(&format!("PUT /dav/{} ", row.filename))
    );
    assert!(
        sent.headers
            .to_ascii_lowercase()
            .contains("if-none-match: *")
    );
    assert!(
        sent.headers
            .to_ascii_lowercase()
            .contains("authorization: basic ")
    );
    assert_eq!(sent.bytes, fs::read(zip.path()).unwrap());
    let mut body = String::from("<D:multistatus xmlns:D=\"DAV:\">");
    for dir in [
        "/dav/",
        "https://foreign.invalid/dav/",
        "/dav/nested/",
        "/private/",
    ] {
        body.push_str(&format!(
            "<D:response><D:href>{dir}{}</D:href></D:response>",
            row.filename
        ));
    }
    body.push_str("</D:multistatus>");
    let (port, req) = server("207 Multi-Status", body.into_bytes());
    let rows = webdav::Client::loopback(port, &auth).history(&s).unwrap();
    assert_eq!(rows, [row.clone()]);
    let request = req.join().unwrap();
    assert!(request.headers.starts_with("PROPFIND /dav/ "));
    assert!(request.headers.to_ascii_lowercase().contains("depth: 1"));
    let (port, req) = server("200 OK", sent.bytes);
    let mut received = tempfile::tempfile().unwrap();
    webdav::Client::loopback(port, &auth)
        .get(&row.filename, &mut received)
        .unwrap();
    assert!(req.join().unwrap().headers.starts_with("GET /dav/"));
    assert_eq!(archive::digest(&mut received).unwrap(), row.sha256);
    received.rewind().unwrap();
    archive::verify(&mut received).unwrap();
}

#[test]
fn webdav_does_not_follow_redirects_or_accept_ambiguous_writes() {
    let auth = auth();
    let dir = tempfile::tempdir().unwrap();
    let s = scope(dir.path());
    for (status, error) in [
        ("302 Found\r\nLocation: /other/", Failure::Response),
        ("401 Unauthorized", Failure::Authentication),
        ("412 Precondition Failed", Failure::AlreadyExists),
        ("204 No Content", Failure::Response),
    ] {
        let (port, req) = server(status, vec![]);
        let err = webdav::Client::loopback(port, &auth)
            .put("example.mcworld", tempfile::tempfile().unwrap())
            .unwrap_err();
        assert_eq!(err, error);
        req.join().unwrap();
    }
    for data in [
        "<!DOCTYPE d><multistatus></multistatus>",
        "<html></html>",
        "<multistatus><response>",
    ] {
        let (port, req) = server("207 Multi-Status", data.as_bytes().to_vec());
        assert_eq!(
            webdav::Client::loopback(port, &auth).history(&s),
            Err(Failure::Response)
        );
        req.join().unwrap();
    }
}

#[test]
fn deeply_nested_storage_does_not_break_windows_publication() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let s = scope(root);
    let world = sample(root);
    let storage = root.join("备份".repeat(32)).join("BMCBL".repeat(19));
    let dest = storage.join("user-copies").join("archive".repeat(13));
    fs::create_dir_all(&dest).unwrap();
    let conn = Connection::folder(storage.clone());
    let row = s
        .publish(
            &conn,
            archive::package_checked(&world, || Ok(())).unwrap(),
            "云存档测试 · 96 区块",
        )
        .unwrap();
    assert!(storage.join(&row.filename).to_string_lossy().len() > 260);
    assert_eq!(s.history(&conn).unwrap(), [row.clone()]);
    let copy = s.save_copy(&conn, &row, &dest).unwrap();
    assert_eq!(
        archive::digest(&mut fs::File::open(copy).unwrap()).unwrap(),
        row.sha256
    );
}

#[test]
fn matching_sha_cannot_hide_bad_nbt_or_broken_manifest_pointer() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path();
    let world = sample(root);
    let level = fs::read(world.join("level.dat")).unwrap();
    let current = fs::read(world.join("db/CURRENT")).unwrap();
    let manifest = String::from_utf8(current.clone()).unwrap();
    let mut bad = level.clone();
    bad[8] = 0;
    let mut short = level.clone();
    short.truncate(short.len() - 1);
    let dest = tempfile::tempdir().unwrap();
    let s = scope(root);
    let conn = Connection::folder(root.to_path_buf());
    for (data, ptr) in [
        (bad, current.clone()),
        (short, current.clone()),
        (level.clone(), b"MANIFEST-234567\n".to_vec()),
        (level.clone(), b"../file".to_vec()),
    ] {
        fs::write(world.join("level.dat"), &data).unwrap();
        fs::write(world.join("db/CURRENT"), &ptr).unwrap();
        assert!(matches!(
            archive::package_checked(&world, || Ok(())),
            Err(Failure::InvalidWorld)
        ));
        let mut zip = NamedTempFile::new().unwrap();
        let mut writer = zip::ZipWriter::new(zip.as_file_mut());
        for (path, bytes) in [
            ("level.dat".into(), data),
            ("db/CURRENT".into(), ptr),
            (format!("db/{}", manifest.trim()), vec![1]),
        ] {
            writer
                .start_file(path, zip::write::SimpleFileOptions::default())
                .unwrap();
            writer.write_all(&bytes).unwrap();
        }
        writer.finish().unwrap();
        let row = s.publish(&conn, zip, "Invalid").unwrap();
        assert_eq!(
            s.save_copy(&conn, &row, dest.path()),
            Err(Failure::InvalidWorld)
        );
        assert_eq!(fs::read_dir(dest.path()).unwrap().count(), 0);
    }
}

#[test]
fn stream_without_content_length_is_still_bounded() {
    let mut out = tempfile::tempfile().unwrap();
    archive::receive_bounded(&[0_u8; 128][..], &mut out, 128).unwrap();
    out.rewind().unwrap();
    assert_eq!(
        archive::receive_bounded(std::io::repeat(1), &mut out, 128),
        Err(Failure::Limit)
    );
    assert_eq!(out.metadata().unwrap().len(), 129);
}

#[test]
fn import_preview_rechecks_copy_and_rejects_changed_files_and_non_world_packages() {
    let root = tempfile::tempdir().unwrap();
    let s = scope(root.path());
    let world = sample(root.path());
    let store = Connection::folder(root.path().to_path_buf());
    let dir = tempfile::tempdir().unwrap();
    let row = s
        .publish(
            &store,
            archive::package_checked(&world, || Ok(())).unwrap(),
            "fixture",
        )
        .unwrap();
    let copy = s.save_copy(&store, &row, dir.path()).unwrap();
    assert_eq!(s.preview(&row, copy.clone()).unwrap(), copy);
    fs::write(&copy, "modified file").unwrap();
    assert_eq!(s.preview(&row, copy), Err(Failure::CopyChanged));
    let zip = crafted("file", false);
    let row = s.publish(&store, zip, "package").unwrap();
    let path = root.path().join(&row.filename);
    assert_eq!(s.preview(&row, path), Err(Failure::InvalidWorld));
}

#[test]
fn local_player_scan_uses_only_the_selected_gdk_directory() {
    let game = tempfile::tempdir().unwrap();
    let root = GameDataRoot {
        path: std::sync::Arc::from(game.path()),
        build_type: BuildType::Gdk,
        edition: crate::core::minecraft::paths::Edition::Release,
    };
    let players = [
        ("1001100001101001", "First Local"),
        ("1001100001101002", "Second Local"),
    ];
    for (id, name) in players {
        let games = game.path().join("Users").join(id).join("games/com.mojang");
        let world = sample(&games);
        fs::write(world.join("levelname.txt"), name).unwrap();
    }
    let first = local_worlds(&root, players[0].0).unwrap();
    let second = local_worlds(&root, players[1].0).unwrap();
    assert_eq!(first.len(), 1);
    assert_eq!(second.len(), 1);
    assert_eq!(first[0].level_name.as_deref(), Some(players[0].1));
    assert_eq!(second[0].level_name.as_deref(), Some(players[1].1));
    assert_eq!(first[0].gdk_user.as_deref(), Some(players[0].0));
    assert_eq!(second[0].gdk_user.as_deref(), Some(players[1].0));
    assert!(local_worlds(&root, "").is_err());
    assert!(local_worlds(&root, "../10").is_err());
    assert!(local_worlds(&root, players[0].1).is_err());
}

#[test]
fn custom_title_cannot_change_scope_or_copy_paths() {
    let s = Scope::new("Instance", "D:/Fixture", Some("1001100001101001"));
    let size = "a".repeat(64);
    let custom = snapshot_title("  自定义 备份  ").unwrap().unwrap();
    let row = s.snapshot(custom, size);
    assert_eq!(row.title, "自定义 备份");
    assert_eq!(s.parse(&row.filename), Some(row.clone()));
    assert_eq!(Path::new(&row.copy_name()).components().count(), 1);
    assert!(
        Scope::new("Instance", "D:/Fixture", Some("1001100001101002"))
            .parse(&row.filename)
            .is_none()
    );
    assert_eq!(snapshot_title(" "), Ok(None));
    assert_eq!(
        snapshot_title("../../../elsewhere"),
        Err(Failure::SnapshotName)
    );
    assert_eq!(snapshot_title(&"世".repeat(15)), Err(Failure::SnapshotName));
}

#[test]
fn switching_storage_preserves_instance_settings_and_drops_previous_credentials() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("config.json");
    let profile = profiles::Profile {
        id: Uuid::new_v4(),
        name: "second".into(),
        destination: Destination::WebDav("https://second.example/dav/".into()),
    };
    fs::write(&path, r#"{"enable_redirection":true,"custom_cloud_saves_quota_mb":42,
        "custom_cloud_saves_webdav_endpoint":"https://first.example/dav/",
        "custom_cloud_saves_webdav_password":"test-only"}"#).unwrap();
    let mut object = read_json_object(&path).unwrap();
    apply_storage(&mut object, &profile).unwrap();
    assert_eq!(object["custom_cloud_saves_credential"], profile.credential_id().unwrap());
    write_json_atomically(&path, &object).unwrap();
    let config = read_json_object(&path).unwrap();
    assert_eq!(config["enable_redirection"], true);
    assert_eq!(config["custom_cloud_saves_quota_mb"], 42);
    assert!(!config.contains_key("custom_cloud_saves_webdav_password"));

    fs::write(&path, "{").unwrap();
    assert!(save_bloader_custom_cloud_flags(dir.path(), true, true).is_err());
    assert_eq!(fs::read_to_string(path).unwrap(), "{");
}

#[cfg(target_os = "linux")]
#[test]
fn launch_storage_follows_the_selection_and_rewrites_the_folder_namespace() {
    let folder = profiles::Profile {
        id: Uuid::new_v4(),
        name: "home".into(),
        destination: Destination::Folder(PathBuf::from("/home/player/synced saves")),
    };
    let selected = profiles::Catalog {
        profiles: vec![folder.clone()],
        active: Some(folder.id),
    };
    let mut object = serde_json::json!({
        "enable_custom_cloud_saves": true,
        "custom_cloud_saves_root": "CloudSaves",
        "custom_cloud_saves_webdav_password": "test-only"
    })
    .as_object()
    .unwrap()
    .clone();
    let material = apply_launch_storage(
        &mut object,
        || Ok(selected.clone()),
        |directory| {
            Ok(format!(
                "Z:{}",
                directory.display().to_string().replace('/', "\\")
            ))
        },
    )
    .unwrap();
    assert!(material.is_none());
    assert!(!object.contains_key("custom_cloud_saves_webdav_password"));
    assert_eq!(
        object["custom_cloud_saves_root"],
        "Z:\\home\\player\\synced saves"
    );

    // Disabling custom saves keeps the stored location untouched.
    let mut disabled = object.clone();
    disabled.insert("enable_custom_cloud_saves".into(), false.into());
    let untouched = disabled.clone();
    assert!(
        apply_launch_storage(
            &mut disabled,
            || unreachable!("catalog is not read"),
            |_| { unreachable!("folder location is not rewritten") }
        )
        .unwrap()
        .is_none()
    );
    assert_eq!(disabled, untouched);

    // Enabling without a selected storage is an explicit launch error.
    let mut unselected = object.clone();
    unselected.insert("enable_custom_cloud_saves".into(), true.into());
    assert!(matches!(
        apply_launch_storage(
            &mut unselected,
            || Ok(profiles::Catalog::default()),
            |_| unreachable!("no folder to rewrite")
        ),
        Err(Failure::Profile)
    ));
}
