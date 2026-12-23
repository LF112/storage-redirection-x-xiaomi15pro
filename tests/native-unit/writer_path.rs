use super::linked_writer_path;
use std::fs;

#[test]
fn owner_repair_requires_a_linked_file() {
    let path = std::env::temp_dir().join(format!("srx-writer-{}", std::process::id()));
    let file = fs::File::create_new(&path).unwrap();
    let linked = file.metadata().unwrap();
    fs::remove_file(&path).unwrap();
    let name = path.to_str().unwrap();
    assert_eq!(linked_writer_path(name, &linked), Some(name));
    assert_eq!(
        linked_writer_path(&format!("{name} (deleted)"), &linked),
        None
    );
    assert_eq!(linked_writer_path(name, &file.metadata().unwrap()), None);
}

#[test]
fn deleted_suffix_requires_the_same_backend_inode() {
    // 仅在能访问真实后端的设备上检查，仅读取目录元数据。
    let path = "/data/media/0";
    let Ok(current) = fs::symlink_metadata(path) else {
        return;
    };
    let tagged = format!("{path} (deleted)");
    assert_eq!(linked_writer_path(&tagged, &current), Some(path));
    let other = fs::symlink_metadata("/data/media").unwrap();
    assert_eq!(linked_writer_path(&tagged, &other), None);
}
