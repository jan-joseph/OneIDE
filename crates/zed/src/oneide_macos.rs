use core_foundation::{
    base::TCFType,
    string::{CFString, CFStringRef},
};
use objc2_foundation::NSBundle;
use std::{
    ffi::{CStr, c_char, c_int, c_void},
    ptr,
};

// ONEIDE: begin. Update LaunchServices display name for unbundled `cargo run` sessions
// so the macOS menu bar reflects the app menu title instead of the raw `zed` binary name.
pub(super) fn set_unbundled_app_display_name(name: &str) {
    if option_env!("ZED_BUNDLE").is_some()
        || name.is_empty()
        || NSBundle::mainBundle().bundleIdentifier().is_some()
    {
        return;
    }

    const RTLD_LAZY: c_int = 0x1;
    const RTLD_NOLOAD: c_int = 0x10;
    const LS_DEFAULT_SESSION_ID: c_int = -2;
    const LAUNCH_SERVICES_PATH: &CStr =
        c"/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/LaunchServices";

    unsafe extern "C" {
        fn dlopen(filename: *const c_char, flag: c_int) -> *mut c_void;
        fn dlsym(handle: *mut c_void, symbol: *const c_char) -> *mut c_void;
        fn dlclose(handle: *mut c_void) -> c_int;
    }

    type GetCurrentApplicationAsnFn = unsafe extern "C" fn() -> *mut c_void;
    type SetApplicationInformationItemFn = unsafe extern "C" fn(
        session_id: c_int,
        asn: *const c_void,
        key: CFStringRef,
        value: *const c_void,
        set_info: *mut *const c_void,
    ) -> i32;

    unsafe {
        let mut handle = dlopen(LAUNCH_SERVICES_PATH.as_ptr(), RTLD_LAZY | RTLD_NOLOAD);
        if handle.is_null() {
            handle = dlopen(LAUNCH_SERVICES_PATH.as_ptr(), RTLD_LAZY);
        }
        if handle.is_null() {
            return;
        }

        let get_asn_sym = dlsym(handle, c"_LSGetCurrentApplicationASN".as_ptr());
        let set_item_sym = dlsym(handle, c"_LSSetApplicationInformationItem".as_ptr());
        let key_sym = dlsym(handle, c"_kLSDisplayNameKey".as_ptr());

        if !get_asn_sym.is_null() && !set_item_sym.is_null() && !key_sym.is_null() {
            let get_asn: GetCurrentApplicationAsnFn = std::mem::transmute(get_asn_sym);
            let set_item: SetApplicationInformationItemFn = std::mem::transmute(set_item_sym);
            let display_name_key = *key_sym.cast::<CFStringRef>();
            let asn = get_asn();
            if !asn.is_null() && !display_name_key.is_null() {
                let cf_name = CFString::new(name);
                let status = set_item(
                    LS_DEFAULT_SESSION_ID,
                    asn,
                    display_name_key,
                    cf_name.as_concrete_TypeRef().cast::<c_void>(),
                    ptr::null_mut(),
                );
                if status != 0 {
                    log::debug!("_LSSetApplicationInformationItem failed with status {status}");
                }
            }
        }

        let close_status = dlclose(handle);
        if close_status != 0 {
            log::debug!("dlclose(LaunchServices) failed with status {close_status}");
        }
    }
}
// ONEIDE: end
