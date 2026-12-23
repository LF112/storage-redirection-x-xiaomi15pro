use super::{RuntimeFlow, abi};

#[test]
fn early_returns_release_the_loader_api() {
    for skip in [true, false] {
        let mut flow = RuntimeFlow::new();
        flow.should_skip_post_work = skip;
        flow.api = Some(abi::Api::new(std::ptr::null_mut()));
        flow.post_app_specialize(std::ptr::null());
        assert!(flow.api.is_none());
    }
}
