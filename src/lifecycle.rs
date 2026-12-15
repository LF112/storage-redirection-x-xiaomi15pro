mod boot;
mod companion;
mod companion_mount;
mod companion_policy;
mod companion_request;
mod hyos;
pub(crate) mod hyos_request;
mod mount_request;
mod mount_timing;
mod specialize_post;
mod specialize_pre;
mod visibility_mount;

use crate::java_hook;
use crate::logging::Logger;
use crate::platform::module_paths;
use crate::zygisk::{abi, jni};

pub(crate) use companion::run_brokered_hyos_request;
pub(crate) use companion::{run_companion_pipeline, write_status as write_companion_status};
pub(crate) use hyos_request::specialize as specialize_hyos;

pub struct RuntimeFlow {
    api: Option<abi::Api>,
    env: *mut jni_sys::JNIEnv,
    package_name: String,
    app_data_dir: String,
    app_pid: i32,
    app_uid: i32,
    should_redirect: bool,
    should_monitor: bool,
    /// 本应用是否处于仅映射模式：只建立路径映射，不做存储根重定向。
    ///
    /// 挂载落定判据需要它：仅映射模式**不会**产生沙箱根挂载，用"沙箱根已出现"去等会导致
    /// 每个这类应用的启动都空等满预算（见 `specialize_post::conclude_mount_readiness`）。
    is_mapping_mode_only: bool,
    is_mount_applied: bool,
    is_mount_request_sent: bool,
    visibility_mount: Option<std::io::Result<visibility_mount::VisibilityMount>>,
    deferred_mount_payload: String,
    is_system_writer_hook_redirect: bool,
    should_install_app_redirect_hook: bool,
    is_system_writer_boot_lite: bool,
    is_file_monitor_ui: bool,
    /// 本进程是否属于「诊断上必须在无 verbose 时也留痕」的系统链路
    /// （MediaProvider / 代写者 / 共享组 / 监视桥接 / 文件选择 UI）。
    ///
    /// 这类进程的 specialize 结论一旦丢失，事后就只能靠猜：真机实测
    /// android.process.media 因为走 bypass 分支、且 info 会被 verbose 门禁挡掉，
    /// 于是 running.log 与 logcat 里都完全看不到它。
    is_diagnostic_process: bool,
    should_install_fuse_fix: bool,
    should_skip_post_work: bool,
    should_keep_module_loaded: bool,
    module_dir_fd: i32,
}

// SAFETY: 实例只通过全局 Mutex 串行访问，裸指针只做句柄透传
unsafe impl Send for RuntimeFlow {}
// SAFETY: 共享访问由 Mutex 同步，当前实现不在并发路径解引用裸指针
unsafe impl Sync for RuntimeFlow {}

impl RuntimeFlow {
    pub fn new() -> Self {
        Self {
            api: None,
            env: std::ptr::null_mut(),
            package_name: String::new(),
            app_data_dir: String::new(),
            app_pid: -1,
            app_uid: -1,
            should_redirect: false,
            should_monitor: false,
            is_mapping_mode_only: false,
            is_mount_applied: false,
            is_mount_request_sent: false,
            visibility_mount: None,
            deferred_mount_payload: String::new(),
            is_system_writer_hook_redirect: false,
            should_install_app_redirect_hook: false,
            is_system_writer_boot_lite: false,
            is_file_monitor_ui: false,
            is_diagnostic_process: false,
            should_install_fuse_fix: false,
            should_skip_post_work: false,
            should_keep_module_loaded: false,
            module_dir_fd: -1,
        }
    }

    pub fn on_load(&mut self, api: abi::Api, env: *mut jni_sys::JNIEnv) {
        Logger::init(Some("zygisk"));
        self.api = Some(api);
        // 供 hook 运行期（MP 进程 open:create 应答前）连接 companion 代执行
        // 特权操作；保存本身无成本，仅 MP 进程的 hook 会真正使用。
        crate::hook::companion_api::save_companion_api(&api);
        self.env = env;
        self.module_dir_fd = -1;
        jni::init_java_vm(env);
        boot::log_boot_summary_once();
    }

    pub fn pre_server_specialize(&mut self) {
        // Zygisk 的 exemptFd 只对应用特化有效，system_server 不能依赖该 FD。
    }

    pub fn post_server_specialize(&mut self, _args: *const abi::ServerSpecializeArgs) {
        Logger::init(Some("system_server"));
        if java_hook::install_package_services(self.env, module_paths::SYSTEM_BRIDGE_DIR) {
            log::info!("package services installed");
        } else {
            log::warn!("package services install failed");
        }
        if let Some(api) = self.api.as_ref() {
            api.set_option(abi::ZygiskOption::DlcloseModuleLibrary);
        }
    }
}
