use std::{
    ffi::{CString, OsStr, OsString, c_char, c_int, c_void},
    fs,
    path::{Path, PathBuf},
    ptr,
    time::Duration,
};

use serde::{Deserialize, Serialize};

use crate::{
    plugin_encoding::{decode_ansi, decode_ansi_ptr, decode_wide_ptr, encode_wide},
    plugin_loader::Library,
    plugin_worker::{self, WorkerMessages},
};

const WORKER: &str = "--wfx-worker";
const TIMEOUT: Duration = Duration::from_secs(15);
const MAX_ENTRIES: usize = 256;

#[repr(C, packed)]
#[derive(Clone, Copy)]
pub struct FileTime {
    pub low: u32,
    pub high: u32,
}

#[repr(C, packed)]
#[derive(Clone, Copy)]
pub struct Win32FindDataA {
    pub attributes: u32,
    pub creation_time: FileTime,
    pub last_access_time: FileTime,
    pub last_write_time: FileTime,
    pub size_high: u32,
    pub size_low: u32,
    pub reserved0: u32,
    pub reserved1: u32,
    pub file_name: [c_char; 260],
    pub alternate_name: [c_char; 14],
}

#[repr(C, packed)]
#[derive(Clone, Copy)]
pub struct Win32FindDataW {
    pub attributes: u32,
    pub creation_time: FileTime,
    pub last_access_time: FileTime,
    pub last_write_time: FileTime,
    pub size_high: u32,
    pub size_low: u32,
    pub reserved0: u32,
    pub reserved1: u32,
    pub file_name: [u16; 260],
    pub alternate_name: [u16; 14],
}

#[repr(C)]
pub struct FsDefaultParamStruct {
    pub size: c_int,
    pub plugin_interface_version_low: u32,
    pub plugin_interface_version_high: u32,
    pub default_ini_name: [c_char; 260],
}

type ProgressProc = unsafe extern "C" fn(c_int, *mut c_char, *mut c_char, c_int) -> c_int;
type LogProc = unsafe extern "C" fn(c_int, c_int, *mut c_char);
type RequestProc =
    unsafe extern "C" fn(c_int, c_int, *mut c_char, *mut c_char, *mut c_char, c_int) -> c_int;
type ProgressProcW = unsafe extern "C" fn(c_int, *mut u16, *mut u16, c_int) -> c_int;
type LogProcW = unsafe extern "C" fn(c_int, c_int, *mut u16);
type RequestProcW =
    unsafe extern "C" fn(c_int, c_int, *mut u16, *mut u16, *mut u16, c_int) -> c_int;

type FsInit = unsafe extern "C" fn(c_int, ProgressProc, LogProc, RequestProc) -> c_int;
type FsInitW = unsafe extern "C" fn(c_int, ProgressProcW, LogProcW, RequestProcW) -> c_int;
type FsFindFirst = unsafe extern "C" fn(*mut c_char, *mut Win32FindDataA) -> *mut c_void;
type FsFindNext = unsafe extern "C" fn(*mut c_void, *mut Win32FindDataA) -> c_int;
type FsFindFirstW = unsafe extern "C" fn(*mut u16, *mut Win32FindDataW) -> *mut c_void;
type FsFindNextW = unsafe extern "C" fn(*mut c_void, *mut Win32FindDataW) -> c_int;
type FsFindClose = unsafe extern "C" fn(*mut c_void) -> c_int;
type FsGetDefRootName = unsafe extern "C" fn(*mut c_char, c_int);
type FsSetDefaultParams = unsafe extern "C" fn(*mut FsDefaultParamStruct);

#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub struct WfxProbe {
    pub root_name: String,
    pub entries: Vec<String>,
    pub wide_api: bool,
}

fn default_params() -> FsDefaultParamStruct {
    let mut params = FsDefaultParamStruct {
        size: std::mem::size_of::<FsDefaultParamStruct>() as c_int,
        plugin_interface_version_low: 0,
        plugin_interface_version_high: 2,
        default_ini_name: [0; 260],
    };
    let ini = b"/tmp/ar4ycommander-wfx.ini";
    for (destination, source) in params.default_ini_name.iter_mut().zip(ini) {
        *destination = *source as c_char;
    }
    params
}

unsafe extern "C" fn progress_callback(
    _plugin: c_int,
    _source: *mut c_char,
    _target: *mut c_char,
    _percent: c_int,
) -> c_int {
    0
}

unsafe extern "C" fn log_callback(_plugin: c_int, _kind: c_int, _message: *mut c_char) {}

unsafe extern "C" fn request_callback(
    _plugin: c_int,
    _kind: c_int,
    _title: *mut c_char,
    _text: *mut c_char,
    _returned: *mut c_char,
    _maxlen: c_int,
) -> c_int {
    0
}

unsafe extern "C" fn progress_callback_w(
    _plugin: c_int,
    _source: *mut u16,
    _target: *mut u16,
    _percent: c_int,
) -> c_int {
    0
}

unsafe extern "C" fn log_callback_w(_plugin: c_int, _kind: c_int, _message: *mut u16) {}

unsafe extern "C" fn request_callback_w(
    _plugin: c_int,
    _kind: c_int,
    _title: *mut u16,
    _text: *mut u16,
    _returned: *mut u16,
    _maxlen: c_int,
) -> c_int {
    0
}

fn invalid_handle(handle: *mut c_void) -> bool {
    handle.is_null() || handle as isize == -1
}

fn native_probe(plugin: &Path, root: &str) -> Result<WfxProbe, String> {
    let library = Library::open(plugin, crate::tr!("Не удалось открыть WFX-плагин."))?;
    unsafe {
        let close = library
            .symbol::<FsFindClose>(c"FsFindClose")
            .ok_or_else(|| {
                crate::tr!("В библиотеке WFX отсутствуют обязательные функции.").to_owned()
            })?;
        let set_defaults = library.symbol::<FsSetDefaultParams>(c"FsSetDefaultParams");
        let get_root = library.symbol::<FsGetDefRootName>(c"FsGetDefRootName");
        let ansi = (
            library.symbol::<FsInit>(c"FsInit"),
            library.symbol::<FsFindFirst>(c"FsFindFirst"),
            library.symbol::<FsFindNext>(c"FsFindNext"),
        );
        let wide = (
            library.symbol::<FsInitW>(c"FsInitW"),
            library.symbol::<FsFindFirstW>(c"FsFindFirstW"),
            library.symbol::<FsFindNextW>(c"FsFindNextW"),
        );
        let use_wide = ansi.0.is_none() || ansi.1.is_none() || ansi.2.is_none();
        if use_wide && (wide.0.is_none() || wide.1.is_none() || wide.2.is_none()) {
            return Err(crate::tr!("В библиотеке WFX отсутствуют обязательные функции.").into());
        }

        let init_result = if use_wide {
            (wide.0.expect("checked"))(0, progress_callback_w, log_callback_w, request_callback_w)
        } else {
            (ansi.0.expect("checked"))(0, progress_callback, log_callback, request_callback)
        };
        if init_result != 0 {
            return Err(crate::tr!("WFX-плагин не инициализировался.").into());
        }

        if let Some(set_defaults) = set_defaults {
            let mut params = default_params();
            set_defaults(&mut params);
        }

        let root_name = if let Some(get_root) = get_root {
            let mut buffer = [0 as c_char; 260];
            get_root(buffer.as_mut_ptr(), buffer.len() as c_int);
            decode_ansi(std::slice::from_raw_parts(
                buffer.as_ptr().cast::<u8>(),
                buffer.len(),
            ))
        } else {
            String::new()
        };

        let mut entries = Vec::new();
        if use_wide {
            let find_first = wide.1.expect("checked");
            let find_next = wide.2.expect("checked");
            let encoded = wide_string(root)?;
            let mut data = std::mem::zeroed::<Win32FindDataW>();
            let handle = find_first(encoded.as_ptr().cast_mut(), &mut data);
            if invalid_handle(handle) {
                return Err(crate::tr!("WFX-плагин не вернул список файлов.").into());
            }
            entries.push(decode_wide_ptr(
                ptr::addr_of!(data.file_name).cast::<u16>(),
                260,
            ));
            while entries.len() < MAX_ENTRIES {
                let mut next = std::mem::zeroed::<Win32FindDataW>();
                if find_next(handle, &mut next) == 0 {
                    break;
                }
                entries.push(decode_wide_ptr(
                    ptr::addr_of!(next.file_name).cast::<u16>(),
                    260,
                ));
            }
            let _ = close(handle);
        } else {
            let find_first = ansi.1.expect("checked");
            let find_next = ansi.2.expect("checked");
            let encoded = CString::new(root.as_bytes()).map_err(|error| error.to_string())?;
            let mut data = std::mem::zeroed::<Win32FindDataA>();
            let handle = find_first(encoded.as_ptr().cast_mut(), &mut data);
            if invalid_handle(handle) {
                return Err(crate::tr!("WFX-плагин не вернул список файлов.").into());
            }
            entries.push(decode_ansi_ptr(
                ptr::addr_of!(data.file_name).cast::<c_char>(),
                260,
            ));
            while entries.len() < MAX_ENTRIES {
                let mut next = std::mem::zeroed::<Win32FindDataA>();
                if find_next(handle, &mut next) == 0 {
                    break;
                }
                entries.push(decode_ansi_ptr(
                    ptr::addr_of!(next.file_name).cast::<c_char>(),
                    260,
                ));
            }
            let _ = close(handle);
        }

        Ok(WfxProbe {
            root_name,
            entries,
            wide_api: use_wide,
        })
    }
}

fn wide_string(value: &str) -> Result<Vec<u16>, String> {
    encode_wide(value, Some(32_768), crate::tr!("Путь WFX слишком длинный."))
}

#[allow(dead_code)]
pub fn probe(plugin: &Path, root: &str) -> Result<WfxProbe, String> {
    run_worker(plugin, root)
}

fn run_worker(plugin: &Path, root: &str) -> Result<WfxProbe, String> {
    let args = [
        OsString::from("probe"),
        plugin.as_os_str().to_owned(),
        OsString::from(root),
    ];
    plugin_worker::run_worker(
        ".ar4y-wfx-",
        WORKER,
        &args,
        TIMEOUT,
        None,
        WorkerMessages {
            create_dir: crate::tr!("Не удалось создать временную папку WFX: {error}"),
            spawn: crate::tr!("Не удалось запустить WFX-плагин: {error}"),
            timeout: crate::tr!("WFX-плагин не ответил вовремя."),
            cancelled: crate::tr!("Операция прервана."),
            failed: crate::tr!("Сбой WFX-плагина ({status})."),
            invalid_response: crate::tr!("WFX-плагин вернул некорректный ответ."),
        },
        |value| {
            serde_json::from_str(value).map_err(|error| {
                crate::trf!(
                    "WFX-плагин вернул некорректный ответ: {error}",
                    error = error
                )
            })
        },
    )
}

pub fn maybe_run_worker() -> bool {
    let mut args = std::env::args_os().skip(1);
    if args.next().as_deref() != Some(OsStr::new(WORKER)) {
        return false;
    }
    let result = (|| {
        let operation = args
            .next()
            .and_then(|value| value.into_string().ok())
            .ok_or("Missing operation")?;
        if operation != "probe" {
            return Err("Unknown WFX operation".to_owned());
        }
        let plugin = PathBuf::from(args.next().ok_or("Missing plugin")?);
        let root = args
            .next()
            .ok_or("Missing root")?
            .into_string()
            .map_err(|_| "Root is not valid UTF-8".to_owned())?;
        let result_path = PathBuf::from(args.next().ok_or("Missing result path")?);
        let probe = native_probe(&plugin, &root)?;
        let reply = serde_json::to_string(&probe).map_err(|error| error.to_string())?;
        fs::write(&result_path, format!("ok\n{reply}")).map_err(|error| error.to_string())
    })();
    if let Err(error) = result {
        if let Some(path) = std::env::args_os().nth(5) {
            let _ = fs::write(PathBuf::from(path), format!("error\n{error}"));
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::mem::size_of;

    #[test]
    fn wfx_abi_layout_matches_double_commander_linux_sdk() {
        assert_eq!(size_of::<Win32FindDataA>(), 318);
        assert_eq!(size_of::<Win32FindDataW>(), 592);
        assert_eq!(size_of::<FsDefaultParamStruct>(), 272);
    }

    #[test]
    fn fixture_initializes_and_lists_root() -> Result<(), String> {
        let Some(plugin) = compile_fixture()? else {
            return Ok(());
        };
        let probe = native_probe(&plugin, "/")?;
        assert_eq!(probe.root_name, "FixtureRoot");
        assert_eq!(probe.entries, ["first", "second"]);
        assert!(!probe.wide_api);
        Ok(())
    }

    fn compile_fixture() -> Result<Option<PathBuf>, String> {
        let root = tempfile::tempdir().map_err(|error| error.to_string())?;
        let source = root.path().join("wfx_fixture.c");
        let library = root.path().join("wfx_fixture.so");
        fs::write(&source, FIXTURE_SOURCE).map_err(|error| error.to_string())?;
        let status = std::process::Command::new("cc")
            .args(["-shared", "-fPIC", "-O2", "-o"])
            .arg(&library)
            .arg(&source)
            .status();
        let Ok(status) = status else {
            return Ok(None);
        };
        if !status.success() {
            return Err(format!("cc failed with {status}"));
        }
        Ok(Some(root.keep().join("wfx_fixture.so")))
    }

    const FIXTURE_SOURCE: &str = r#"
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

typedef struct __attribute__((packed)) {
    uint32_t low, high;
} FILETIME;
typedef struct __attribute__((packed)) {
    uint32_t attr;
    FILETIME created, accessed, written;
    uint32_t size_high, size_low, reserved0, reserved1;
    char name[260];
    char alternate[14];
} FindData;
typedef struct {
    int size;
    uint32_t low, high;
    char ini[260];
} Params;

static int initialized = 0;
static int configured = 0;
typedef struct { int index; } State;

int FsInit(int number, void *progress, void *log, void *request) {
    (void)number; (void)progress; (void)log; (void)request;
    initialized = 1;
    return 0;
}
void FsSetDefaultParams(Params *params) {
    configured = params->size == 272 && params->high == 2;
}
void FsGetDefRootName(char *name, int maxlen) {
    if (maxlen > 0) {
        strncpy(name, "FixtureRoot", (size_t)maxlen - 1);
        name[maxlen - 1] = 0;
    }
}
void *FsFindFirst(char *path, FindData *data) {
    if (!initialized || !configured || strcmp(path, "/") != 0) return (void *)-1;
    State *state = (State *)calloc(1, sizeof(State));
    memset(data, 0, sizeof(*data));
    strcpy(data->name, "first");
    return state;
}
int FsFindNext(void *handle, FindData *data) {
    State *state = (State *)handle;
    memset(data, 0, sizeof(*data));
    if (state->index++ == 0) {
        strcpy(data->name, "second");
        return 1;
    }
    return 0;
}
int FsFindClose(void *handle) {
    free(handle);
    return 0;
}
"#;
}
