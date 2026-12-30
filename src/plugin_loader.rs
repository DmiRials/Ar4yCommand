use std::{
    ffi::{CStr, CString, c_char, c_int, c_void},
    os::unix::ffi::OsStrExt,
    path::Path,
};

#[link(name = "dl")]
unsafe extern "C" {
    fn dlopen(name: *const c_char, flags: c_int) -> *mut c_void;
    fn dlsym(handle: *mut c_void, name: *const c_char) -> *mut c_void;
    fn dlclose(handle: *mut c_void) -> c_int;
    fn dlerror() -> *const c_char;
}

pub(crate) struct Library {
    handle: *mut c_void,
}

impl Drop for Library {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            unsafe {
                dlclose(self.handle);
            }
        }
    }
}

impl Library {
    pub(crate) fn open(path: &Path, fallback_error: &'static str) -> Result<Self, String> {
        let path = CString::new(path.as_os_str().as_bytes()).map_err(|error| error.to_string())?;
        unsafe {
            let handle = dlopen(path.as_ptr(), 2); // RTLD_NOW
            if handle.is_null() {
                let error = dlerror();
                return Err(if error.is_null() {
                    fallback_error.to_owned()
                } else {
                    CStr::from_ptr(error).to_string_lossy().into_owned()
                });
            }
            Ok(Self { handle })
        }
    }

    pub(crate) unsafe fn symbol<T: Copy>(&self, name: &'static CStr) -> Option<T> {
        let address = unsafe { dlsym(self.handle, name.as_ptr()) };
        (!address.is_null()).then(|| unsafe { std::mem::transmute_copy(&address) })
    }
}
