use super::{
    FuseRedirectFs,
    config::FuseRedirectConfig,
    policy::{OperationKind, RedirectPolicy},
};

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
