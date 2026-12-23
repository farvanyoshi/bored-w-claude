//! Loads Chromium's library at run time, so that cellsurf starts (and runs
//! the native engine) on a machine without it.
//!
//! The `cef` crate calls the library's C functions by name. This module
//! defines every one of them as a jump through a pointer, and [`load`] opens
//! the library and fills in the pointers. `cef`'s `dox` feature, meant for
//! building its documentation, keeps its build script from downloading and
//! linking the library itself.

use std::ffi::{c_void, CStr, CString};
use std::path::Path;
use std::sync::atomic::{AtomicPtr, Ordering::Relaxed};
use std::sync::OnceLock;

#[cfg(target_os = "linux")]
const LIBRARY: &str = "libcef.so";
#[cfg(target_os = "macos")]
const LIBRARY: &str = "Chromium Embedded Framework.framework/Chromium Embedded Framework";

/// What a function points to until [`load`] has run.
extern "C" fn missing() {
    eprintln!("cellsurf: Chromium was called before it was loaded");
    std::process::abort();
}

macro_rules! functions {
    ($($name:ident)*) => {
        #[allow(non_upper_case_globals)]
        mod slot {
            use super::*;
            $(pub static $name: AtomicPtr<c_void> = AtomicPtr::new(missing as *mut c_void);)*
        }
        const FUNCTIONS: &[(&str, &AtomicPtr<c_void>)] =
            &[$((concat!(stringify!($name), "\0"), &slot::$name)),*];
        $(jump!($name);)*
    };
}

#[cfg(all(target_os = "linux", target_arch = "x86_64"))]
macro_rules! jump {
    ($name:ident) => {
        std::arch::global_asm!(
            concat!(".globl ", stringify!($name)),
            concat!(".hidden ", stringify!($name)),
            concat!(".type ", stringify!($name), ",@function"),
            concat!(stringify!($name), ":"),
            "jmp qword ptr [rip + {slot}]",
            slot = sym slot::$name,
        );
    };
}
#[cfg(all(target_os = "linux", target_arch = "aarch64"))]
macro_rules! jump {
    ($name:ident) => {
        std::arch::global_asm!(
            concat!(".globl ", stringify!($name)),
            concat!(".hidden ", stringify!($name)),
            concat!(".type ", stringify!($name), ",@function"),
            ".p2align 2",
            concat!(stringify!($name), ":"),
            "adrp x16, {slot}",
            "ldr x16, [x16, :lo12:{slot}]",
            "br x16",
            slot = sym slot::$name,
        );
    };
}
#[cfg(all(target_os = "macos", target_arch = "x86_64"))]
macro_rules! jump {
    ($name:ident) => {
        std::arch::global_asm!(
            concat!(".globl _", stringify!($name)),
            concat!(".private_extern _", stringify!($name)),
            concat!("_", stringify!($name), ":"),
            "jmp qword ptr [rip + {slot}]",
            slot = sym slot::$name,
        );
    };
}
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
macro_rules! jump {
    ($name:ident) => {
        std::arch::global_asm!(
            concat!(".globl _", stringify!($name)),
            concat!(".private_extern _", stringify!($name)),
            ".p2align 2",
            concat!("_", stringify!($name), ":"),
            "adrp x16, {slot}@PAGE",
            "ldr x16, [x16, {slot}@PAGEOFF]",
            "br x16",
            slot = sym slot::$name,
        );
    };
}

// The `pub fn cef_*` of cef-dll-sys's bindings: a name missing here is a
// link error.
functions! {
    cef_add_cross_origin_whitelist_entry cef_api_hash cef_api_version cef_base64_decode
    cef_base64_encode cef_basetime_now cef_begin_tracing cef_binary_value_create
    cef_browser_host_create_browser cef_browser_host_create_browser_sync
    cef_browser_host_get_browser_by_identifier cef_browser_view_create
    cef_browser_view_get_for_browser cef_clear_cross_origin_whitelist
    cef_clear_scheme_handler_factories cef_command_line_create cef_command_line_get_global
    cef_component_updater_get cef_cookie_manager_get_global_manager cef_crash_reporting_enabled
    cef_create_directory cef_create_new_temp_directory cef_create_temp_directory_in_directory
    cef_create_url cef_currently_on cef_delete_file cef_dictionary_value_create
    cef_directory_exists cef_display_convert_screen_point_from_pixels
    cef_display_convert_screen_point_to_pixels cef_display_convert_screen_rect_from_pixels
    cef_display_convert_screen_rect_to_pixels cef_display_get_alls cef_display_get_count
    cef_display_get_matching_bounds cef_display_get_nearest_point cef_display_get_primary
    cef_do_message_loop_work cef_drag_data_create cef_end_tracing cef_execute_process
    cef_format_url_for_security_display cef_get_current_platform_thread_handle
    cef_get_current_platform_thread_id cef_get_exit_code cef_get_extensions_for_mime_type
    cef_get_mime_type cef_get_path cef_get_temp_directory cef_id_for_command_id_name
    cef_id_for_pack_resource_name cef_id_for_pack_string_name cef_image_create cef_initialize
    cef_is_cert_status_error cef_is_rtl cef_label_button_create cef_launch_process
    cef_list_value_create cef_load_crlsets_file cef_media_router_get_global
    cef_menu_button_create cef_menu_model_create cef_now_from_system_trace_time cef_panel_create
    cef_parse_json cef_parse_json_buffer cef_parse_jsonand_return_error cef_parse_url
    cef_post_data_create cef_post_data_element_create cef_post_delayed_task cef_post_task
    cef_preference_manager_get_chrome_variations_as_strings
    cef_preference_manager_get_chrome_variations_as_switches cef_preference_manager_get_global
    cef_print_settings_create cef_process_message_create cef_quit_message_loop
    cef_register_scheme_handler_factory cef_remove_cross_origin_whitelist_entry
    cef_request_context_cef_create_context_shared cef_request_context_create_context
    cef_request_context_get_global_context cef_request_create cef_resolve_url
    cef_resource_bundle_get_global cef_response_create cef_run_message_loop
    cef_scroll_view_create cef_server_create cef_set_crash_key_value
    cef_set_nestable_tasks_allowed cef_shared_process_message_builder_create cef_shutdown
    cef_stream_reader_create_for_data cef_stream_reader_create_for_file
    cef_stream_reader_create_for_handler cef_stream_writer_create_for_file
    cef_stream_writer_create_for_handler cef_string_ascii_to_utf16 cef_string_ascii_to_wide
    cef_string_list_alloc cef_string_list_append cef_string_list_clear cef_string_list_copy
    cef_string_list_free cef_string_list_size cef_string_list_value cef_string_map_alloc
    cef_string_map_append cef_string_map_clear cef_string_map_find cef_string_map_free
    cef_string_map_key cef_string_map_size cef_string_map_value cef_string_multimap_alloc
    cef_string_multimap_append cef_string_multimap_clear cef_string_multimap_enumerate
    cef_string_multimap_find_count cef_string_multimap_free cef_string_multimap_key
    cef_string_multimap_size cef_string_multimap_value cef_string_userfree_utf16_alloc
    cef_string_userfree_utf16_free cef_string_userfree_utf8_alloc cef_string_userfree_utf8_free
    cef_string_userfree_wide_alloc cef_string_userfree_wide_free cef_string_utf16_clear
    cef_string_utf16_cmp cef_string_utf16_set cef_string_utf16_to_lower
    cef_string_utf16_to_upper cef_string_utf16_to_utf8 cef_string_utf16_to_wide
    cef_string_utf8_clear cef_string_utf8_cmp cef_string_utf8_set cef_string_utf8_to_utf16
    cef_string_utf8_to_wide cef_string_wide_clear cef_string_wide_cmp cef_string_wide_set
    cef_string_wide_to_utf16 cef_string_wide_to_utf8 cef_task_manager_get
    cef_task_runner_get_for_current_thread cef_task_runner_get_for_thread cef_textfield_create
    cef_thread_create cef_time_delta cef_time_from_basetime cef_time_from_doublet
    cef_time_from_timet cef_time_now cef_time_to_basetime cef_time_to_doublet cef_time_to_timet
    cef_uridecode cef_uriencode cef_urlrequest_create cef_v8_backing_store_create
    cef_v8_context_get_current_context cef_v8_context_get_entered_context
    cef_v8_context_in_context cef_v8_stack_trace_get_current cef_v8_value_create_array
    cef_v8_value_create_array_buffer cef_v8_value_create_array_buffer_from_backing_store
    cef_v8_value_create_array_buffer_with_copy cef_v8_value_create_bool cef_v8_value_create_date
    cef_v8_value_create_double cef_v8_value_create_function cef_v8_value_create_int
    cef_v8_value_create_null cef_v8_value_create_object cef_v8_value_create_promise
    cef_v8_value_create_string cef_v8_value_create_uint cef_v8_value_create_undefined
    cef_value_create cef_waitable_event_create cef_window_create_top_level cef_write_json
    cef_xml_reader_create cef_zip_directory cef_zip_reader_create
}
#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    functions! { cef_get_xdisplay }
    pub const ALL: &[(&str, &AtomicPtr<c_void>)] = FUNCTIONS;
}

pub(crate) fn error() -> String {
    // SAFETY: dlerror returns null or a string valid until the next dl call
    // on this thread.
    let e = unsafe { libc::dlerror() };
    if e.is_null() {
        return "unknown error".into();
    }
    unsafe { CStr::from_ptr(e) }.to_string_lossy().into_owned()
}

/// Load Chromium from `dir`, once per process. Later calls return the first
/// result.
#[inline(never)] // the linker must see a use of this object file
pub fn load(dir: &Path) -> Result<(), String> {
    static LOADED: OnceLock<Result<(), String>> = OnceLock::new();
    LOADED.get_or_init(|| open(dir)).clone()
}

fn open(dir: &Path) -> Result<(), String> {
    use std::os::unix::ffi::OsStrExt;
    let path = CString::new(dir.join(LIBRARY).as_os_str().as_bytes()).map_err(|e| e.to_string())?;
    // SAFETY: the library is the one install.rs verified; its initializers
    // are meant to run on dlopen.
    let handle = unsafe { libc::dlopen(path.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
    if handle.is_null() {
        return Err(format!(
            "Chromium could not be loaded: {}{}",
            error(),
            crate::system::missing_library_hint()
        ));
    }
    #[cfg(target_os = "linux")]
    let functions = FUNCTIONS.iter().chain(linux::ALL);
    #[cfg(target_os = "macos")]
    let functions = FUNCTIONS.iter();
    for (name, slot) in functions {
        // SAFETY: `name` ends with a NUL.
        let f = unsafe { libc::dlsym(handle, name.as_ptr().cast()) };
        if f.is_null() {
            return Err(format!(
                "not the Chromium build cellsurf needs: {}",
                error()
            ));
        }
        slot.store(f, Relaxed);
    }
    // held until the process ends: install.rs leaves a version in use alone
    if let Ok(f) = crate::install::in_use_marker(dir) {
        let _ = f.lock_shared();
        std::mem::forget(f);
    }
    // fixes the API version for this process: must come before any other call
    cef::api_hash(cef::sys::CEF_API_VERSION_LAST, 0);
    Ok(())
}
