use super::{
    FuseRedirectFs, OpenFile,
    config::FuseRedirectConfig,
    inode::remap_inode_path,
    policy::{OperationKind, RedirectPolicy},
};
use fuser::FileHandle;
use std::sync::Arc;

fn cache_config() -> FuseRedirectConfig {
    FuseRedirectConfig {
        package_name: "test.cache".into(),
        app_pid: 0,
        app_start_time_ticks: None,
        uid: 10123,
        app_data_dir: "/data/user/0/test.cache".into(),
        redirect_target: "/storage/emulated/0".into(),
        mount_root: Some("/storage/emulated/0".into()),
        real_root_override: None,
        is_file_monitor_enabled: false,
        allowed_real_paths: vec![],
        excluded_real_paths: vec![],
        sandboxed_paths: vec![],
        read_only_paths: vec![],
        blacklisted_paths: vec![],
        path_mappings: vec![],
        is_mapping_mode_only: false,
        is_monitor_only: false,
        is_passthrough_host: true,
        namespace_policy_only: false,
    }
}

#[test]
fn blacklist_blocks_cached_inodes_and_descendants_only_for_this_policy() {
    let mut config = cache_config();
    config.is_mapping_mode_only = true;
    let fs = FuseRedirectFs::new(config.clone()).unwrap();
    let before = RedirectPolicy::new(config.clone()).unwrap();
    let child = "0/Pictures/Hidden/deep/photo.jpg";
    let ino = FuseRedirectFs::ino_for_path_locked(&mut fs.state.write().unwrap(), child);
    assert!(
        fs.backend_for_ino(&before, ino, OperationKind::Read)
            .is_ok()
    );
    config.blacklisted_paths = vec!["/storage/emulated/0/Pictures/Hidden".into()];
    let policy = RedirectPolicy::new(config).unwrap();
    assert_ne!(before.fingerprint, policy.fingerprint);
    assert!(
        fs.backend_for_ino(&policy, ino, OperationKind::Read)
            .is_err()
    );
    assert!(!policy.children_route_uniformly("0/Pictures"));
    for rel in ["0/Pictures/Hidden", "0/pictures/HIDDEN/direct.txt", child] {
        assert!(
            policy
                .backend_for_relative(rel, OperationKind::Read)
                .is_none()
        );
        assert!(
            policy
                .backend_for_relative(rel, OperationKind::Write)
                .is_none()
        );
    }
    for rel in ["0/Pictures", "0/Pictures/Hidden2/photo.jpg"] {
        assert!(
            policy
                .backend_for_relative(rel, OperationKind::Read)
                .is_some()
        );
    }
    assert!(
        fs.backend_for_ino(&before, ino, OperationKind::Read)
            .is_ok()
    );
}

#[test]
fn miui_secret_album_writes_are_scoped_to_the_gallery_and_album() {
    use OperationKind::{Mkdir, Write};

    let mut config = cache_config();
    config.is_monitor_only = true;
    let other_app = RedirectPolicy::new(config.clone()).unwrap();
    config.package_name = "com.miui.gallery".into();
    config.uid += 1;
    let gallery = RedirectPolicy::new(config).unwrap();

    for parent in ["0/MIUI", "0/MIUI/Gallery", "0/MIUI/Gallery/cloud"] {
        assert!(gallery.backend_for_relative(parent, Mkdir).is_some());
        assert!(gallery.backend_for_relative(parent, Write).is_none());
        assert!(other_app.backend_for_relative(parent, Mkdir).is_none());
    }
    for (path, operation) in [
        ("MIUI/Gallery/cloud/secretAlbum", Mkdir),
        ("MIUI/Gallery/cloud/secretAlbum/photo.lsa", Write),
        ("miui/gallery/cloud/secretalbum/video.lsav", Write),
    ] {
        let rel = format!("0/{path}");
        let target = gallery.backend_for_relative(&rel, operation).unwrap();
        assert!(!target.is_read_only);
        assert_eq!(target.path, gallery.real_root.join(path));
        assert!(other_app.backend_for_relative(&rel, operation).is_none());
    }
    for rel in [
        "0/MIUI/Gallery/cloud/secretAlbumBackup/photo.lsa",
        "0/MIUI/Gallery/cloud/photo.lsa",
        "0/MIUI/other/photo.lsa",
        "0/MIUI/Gallery/cloud/secretAlbum/../photo.lsa",
    ] {
        for operation in [Write, Mkdir] {
            assert!(
                gallery.backend_for_relative(rel, operation).is_none(),
                "{rel}"
            );
        }
    }
}

#[test]
fn miui_secret_album_respects_user_and_redirect_rules() {
    let mut config = cache_config();
    config.package_name = "com.miui.gallery".into();
    config.uid += 10 * 100_000;
    config.app_data_dir = "/data/user/10/com.miui.gallery".into();
    config.mount_root = Some("/storage/emulated/10".into());
    config.redirect_target = "/storage/emulated/10".into();
    config.is_mapping_mode_only = true;
    let album = "/storage/emulated/10/MIUI/Gallery/cloud/secretAlbum";
    let photo = "10/MIUI/Gallery/cloud/secretAlbum/photo.lsa";
    let write = |config, rel: &str| {
        RedirectPolicy::new(config)
            .unwrap()
            .backend_for_relative(rel, OperationKind::Write)
    };
    assert!(!write(config.clone(), photo).unwrap().is_read_only);
    let foreign = "0/MIUI/Gallery/cloud/secretAlbum/photo.lsa";
    assert!(write(config.clone(), foreign).unwrap().is_read_only);

    config.read_only_paths = vec![album.into()];
    assert!(write(config.clone(), photo).unwrap().is_read_only);
    config.blacklisted_paths = std::mem::take(&mut config.read_only_paths);
    assert!(write(config.clone(), photo).is_none());
    config.sandboxed_paths = std::mem::take(&mut config.blacklisted_paths);
    assert!(write(config.clone(), photo).unwrap().path.ends_with(
        "Android/data/com.miui.gallery/sdcard/MIUI/Gallery/cloud/secretAlbum/photo.lsa"
    ));
    config.path_mappings = vec![crate::domain::PathMapping::new(
        album.into(),
        "/storage/emulated/10/Pictures/Mapped".into(),
    )];
    assert!(
        write(config, photo)
            .unwrap()
            .path
            .ends_with("Pictures/Mapped/photo.lsa")
    );
}

#[test]
fn moved_photo_uses_the_requesters_view_for_stat_and_timestamp_changes() {
    let mut source = cache_config();
    source.is_mapping_mode_only = true;
    source.blacklisted_paths = vec!["/storage/emulated/0/Pictures/Hidden".into()];
    let fs = FuseRedirectFs::new(source.clone()).unwrap();
    fs.policy_table().register(source.clone()).unwrap();
    let source = Arc::new(RedirectPolicy::new(source).unwrap());

    let mut gallery = cache_config();
    gallery.uid += 1;
    gallery.package_name = "test.gallery".into();
    gallery.is_monitor_only = true;
    let root = std::env::temp_dir().join(format!("srx-move-{}", std::process::id()));
    std::fs::create_dir(&root).unwrap();
    let mut gallery = RedirectPolicy::new(gallery).unwrap();
    gallery.real_root = root.clone();
    gallery.redirect_root = root.clone();
    let gallery = Arc::new(gallery);
    let old = "0/Pictures/Inbox/photo.jpg";
    let new = "0/Pictures/Hidden/photo.jpg";
    let ino = {
        let mut state = fs.state.write().unwrap();
        let ino = FuseRedirectFs::ino_for_path_locked(&mut state, old);
        FuseRedirectFs::remember_policy_for_inode_locked(&mut state, ino, old, &source);
        ino
    };
    fs.backend_for_ino(&source, ino, OperationKind::Read)
        .unwrap();
    let before = gallery
        .backend_for_relative(old, OperationKind::Write)
        .unwrap();
    let after = gallery
        .backend_for_relative(new, OperationKind::Write)
        .unwrap();
    assert!(before.path.starts_with(&root) && after.path.starts_with(&root));
    std::fs::create_dir_all(before.path.parent().unwrap()).unwrap();
    std::fs::create_dir_all(after.path.parent().unwrap()).unwrap();
    std::fs::write(&before.path, b"photo").unwrap();
    std::fs::rename(&before.path, &after.path).unwrap();
    remap_inode_path(&mut fs.state.write().unwrap(), old, new);

    let (target, handle) = fs.setattr_target(&gallery, ino, None).unwrap();
    assert!(handle.is_none());
    assert_eq!(target.path, after.path);
    assert_eq!(
        fs.attr_for_inode(&gallery, gallery.uid.cast_unsigned(), ino)
            .unwrap()
            .size,
        5
    );
    assert_eq!(
        fs.attr_for_inode(&source, source.uid.cast_unsigned(), ino)
            .unwrap_err()
            .code(),
        libc::ENOENT
    );
    assert!(matches!(
        fs.setattr_target(&source, ino, None),
        Err(errno) if errno.code() == libc::ENOENT
    ));
    std::fs::remove_dir_all(root).unwrap();
}

#[test]
fn shared_inode_only_uses_the_opener_for_a_matching_handle() {
    let mut opener = cache_config();
    opener.is_mapping_mode_only = true;
    opener.read_only_paths = vec!["/storage/emulated/0/Pictures/Album".into()];
    let fs = FuseRedirectFs::new(opener.clone()).unwrap();
    fs.policy_table().register(opener.clone()).unwrap();
    let opener = RedirectPolicy::new(opener).unwrap();
    let mut caller = cache_config();
    caller.uid += 1;
    caller.is_monitor_only = true;
    let caller = Arc::new(RedirectPolicy::new(caller).unwrap());
    let rel = "0/Pictures/Album/photo.jpg";
    let ino = {
        let mut state = fs.state.write().unwrap();
        let ino = FuseRedirectFs::ino_for_path_locked(&mut state, rel);
        FuseRedirectFs::remember_policy_for_inode_locked(&mut state, ino, rel, &caller);
        state.files.insert(
            1,
            OpenFile {
                ino,
                opener_uid: opener.uid.cast_unsigned(),
                backend: Arc::new(
                    opener
                        .backend_for_relative(rel, OperationKind::Read)
                        .unwrap(),
                ),
                file: Arc::new(std::fs::File::open("/dev/null").unwrap()),
                backing_key: None,
            },
        );
        ino
    };
    let (path, file) = fs.setattr_target(&caller, ino, None).unwrap();
    assert!(!path.is_read_only && file.is_none());
    let (target, file) = fs
        .setattr_target(&caller, ino, Some(FileHandle(1)))
        .unwrap();
    assert!(target.is_read_only && file.is_some());
    assert!(matches!(
        fs.setattr_target(&caller, ino, Some(FileHandle(2))),
        Err(errno) if errno.code() == libc::EBADF
    ));
    // 系统媒体服务通过跨进程文件描述符读取时，内核可能省略句柄。
    let hidden = fs.policy.for_request(19999, 0);
    assert!(fs.attr_for_inode(&hidden, 1013, ino).is_ok());
    assert!(fs.attr_for_inode(&hidden, 19999, ino).is_err());
}

#[test]
fn lifted_view_filters_other_users_only_for_the_configured_app() {
    let mut config = cache_config();
    config.mount_root = Some("/storage/emulated".into());
    config.is_mapping_mode_only = true;
    let visible = |policy: &RedirectPolicy, rel| {
        policy
            .backend_for_relative(rel, OperationKind::Read)
            .is_some()
    };
    let foreign = "999/Pictures/Hidden/photo.jpg";
    let sibling = "999/Pictures/Hidden2/photo.jpg";
    let baseline = RedirectPolicy::new(config.clone()).unwrap();
    assert!(visible(&baseline, foreign));
    config.blacklisted_paths = vec!["/storage/emulated/0/Pictures/Hidden".into()];
    let blacklist = RedirectPolicy::new(config.clone()).unwrap();
    assert!(!visible(&blacklist, foreign));
    assert!(visible(&blacklist, sibling));
    config.allowed_real_paths = std::mem::take(&mut config.blacklisted_paths);
    config.is_mapping_mode_only = false;
    let isolated = RedirectPolicy::new(config).unwrap();
    assert!(visible(&isolated, "0/Pictures/Hidden/photo.jpg"));
    assert!(!visible(&isolated, foreign));
    assert!(!visible(&isolated, sibling));
    for policy in [&blacklist, &isolated] {
        assert!(visible(policy, "999"));
        assert!(visible(policy, "obb"));
    }
}

#[test]
fn inode_backend_cache_reroutes_after_policy_and_path_changes() {
    let mut config = cache_config();
    let fs = FuseRedirectFs::new(config.clone()).unwrap();
    let before = RedirectPolicy::new(config.clone()).unwrap();
    let ino = {
        let mut state = fs.state.write().unwrap();
        FuseRedirectFs::ino_for_path_locked(&mut state, "0/Download/probe")
    };
    let backend = fs
        .backend_for_ino(&before, ino, OperationKind::Read)
        .unwrap();
    assert!(std::sync::Arc::ptr_eq(
        &backend,
        &fs.backend_for_ino(&before, ino, OperationKind::Read)
            .unwrap()
    ));
    config.path_mappings = vec![crate::domain::PathMapping::new(
        "/storage/emulated/0/Download/probe".into(),
        "/storage/emulated/0/Pictures/probe".into(),
    )];
    let after = RedirectPolicy::new(config.clone()).unwrap();
    assert_ne!(before.fingerprint, after.fingerprint);
    let resolved = fs
        .backend_for_ino(&after, ino, OperationKind::Read)
        .unwrap();
    assert!(resolved.path.ends_with("Pictures/probe"));
    assert_ne!(backend.path, resolved.path);
    assert!(!std::sync::Arc::ptr_eq(&backend, &resolved));
    assert!(std::sync::Arc::ptr_eq(
        &resolved,
        &fs.backend_for_ino(&after, ino, OperationKind::Read)
            .unwrap()
    ));
    config.uid += 1;
    let mut other_uid = RedirectPolicy::new(config).unwrap();
    // 独立验证 UID 守卫，避免策略指纹变化掩盖跨 UID 的缓存误命中。
    other_uid.fingerprint = after.fingerprint;
    assert!(!std::sync::Arc::ptr_eq(
        &resolved,
        &fs.backend_for_ino(&other_uid, ino, OperationKind::Read)
            .unwrap()
    ));
    let cached = fs
        .backend_for_ino(&after, ino, OperationKind::Read)
        .unwrap();
    let stale_generation = super::backend_overlay::snapshot_generation().wrapping_sub(1);
    fs.state
        .write()
        .unwrap()
        .inode_backends
        .get_mut(&ino.0)
        .unwrap()
        .overlay_generation = stale_generation;
    assert!(!std::sync::Arc::ptr_eq(
        &cached,
        &fs.backend_for_ino(&after, ino, OperationKind::Read)
            .unwrap()
    ));
    fs.state
        .write()
        .unwrap()
        .paths_by_inode
        .insert(ino.0, "0/Download/renamed".into());
    assert_eq!(
        fs.backend_for_ino(&before, ino, OperationKind::Read)
            .unwrap()
            .rel,
        "Download/renamed"
    );
}
