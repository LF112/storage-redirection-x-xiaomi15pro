use super::VisibilityMount;

#[test]
fn visibility_result_survives_close_and_early_completion() {
    for success in [true, false] {
        let file = VisibilityMount::create().unwrap();
        let app = VisibilityMount::map(&file).unwrap();
        let companion = VisibilityMount::map(&file).unwrap();
        drop(file);
        companion.complete(success);
        drop(companion);
        assert_eq!(app.wait().is_ok(), success);
    }
}

#[test]
fn visibility_result_wakes_the_waiting_app() {
    let file = VisibilityMount::create().unwrap();
    let app = VisibilityMount::map(&file).unwrap();
    let companion = std::thread::spawn(move || {
        let signal = VisibilityMount::map(&file).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(10));
        signal.complete(true);
    });
    app.wait().unwrap();
    companion.join().unwrap();
}

#[test]
fn visibility_signal_requires_a_fixed_length_mapping() {
    let file = VisibilityMount::create().unwrap();
    assert!(file.set_len(0).is_err());
    assert!(VisibilityMount::map(&std::fs::File::open("/dev/null").unwrap()).is_err());
}
