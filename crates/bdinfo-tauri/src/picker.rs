//! Native shell picker for choosing either a disc folder or an `.iso` image.
//!
//! `tauri-plugin-dialog` (rfd) exposes `pick_file` and `pick_folder` as two
//! mutually exclusive dialogs, so it cannot offer folders and ISO files in one
//! system dialog. On Windows we call `SHBrowseForFolderW` with
//! `BIF_BROWSEINCLUDEFILES`: that is the shell's own namespace browser, showing
//! This PC, every drive, folders *and* files, and returning the selected PIDL.
//! Nothing about the file system is rebuilt inside the webview.

#[cfg(windows)]
mod imp {
    use std::ffi::c_void;
    use std::ptr;

    const BIF_EDITBOX: u32 = 0x0010;
    const BIF_NEWDIALOGSTYLE: u32 = 0x0040;
    const BIF_BROWSEINCLUDEFILES: u32 = 0x4000;
    const MAX_PATH: usize = 260;
    const COINIT_APARTMENTTHREADED: u32 = 0x0002;

    #[repr(C)]
    struct BrowseInfoW {
        hwnd_owner: *mut c_void,
        pidl_root: *const c_void,
        display_name: *mut u16,
        title: *const u16,
        flags: u32,
        callback: *const c_void,
        l_param: isize,
        image: i32,
    }

    #[link(name = "shell32")]
    unsafe extern "system" {
        fn SHBrowseForFolderW(info: *const BrowseInfoW) -> *mut c_void;
        fn SHGetPathFromIDListW(pidl: *const c_void, path: *mut u16) -> i32;
    }

    #[link(name = "ole32")]
    unsafe extern "system" {
        fn CoInitializeEx(reserved: *mut c_void, co_init: u32) -> i32;
        fn CoUninitialize();
        fn CoTaskMemFree(pv: *mut c_void);
    }

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// Returns the chosen filesystem path, or `None` when cancelled.
    pub fn browse() -> Option<String> {
        // SAFETY: the dialog touches no Rust memory; `display` and `path`
        // outlive the call, and the PIDL is freed with its own allocator.
        unsafe {
            if CoInitializeEx(ptr::null_mut(), COINIT_APARTMENTTHREADED) < 0 {
                return None;
            }

            let title = wide("Choose a Blu-ray folder or .iso image");
            let mut display = [0u16; MAX_PATH];
            let mut path = [0u16; MAX_PATH];
            let info = BrowseInfoW {
                hwnd_owner: ptr::null_mut(),
                pidl_root: ptr::null(),
                display_name: display.as_mut_ptr(),
                title: title.as_ptr(),
                flags: BIF_EDITBOX | BIF_NEWDIALOGSTYLE | BIF_BROWSEINCLUDEFILES,
                callback: ptr::null(),
                l_param: 0,
                image: 0,
            };

            let pidl = SHBrowseForFolderW(&info);
            let result = if pidl.is_null() {
                None
            } else if SHGetPathFromIDListW(pidl, path.as_mut_ptr()) != 0 {
                let end = path.iter().position(|&c| c == 0).unwrap_or(path.len());
                Some(String::from_utf16_lossy(&path[..end]))
            } else {
                None
            };

            if !pidl.is_null() {
                CoTaskMemFree(pidl);
            }
            CoUninitialize();
            result
        }
    }
}

#[cfg(windows)]
pub use imp::browse;

/// No shell namespace browser outside Windows; the page falls back to its
/// in-page chooser there.
#[cfg(not(windows))]
pub fn browse() -> Option<String> {
    None
}
