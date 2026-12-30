use std::{
    ffi::{CString, OsStr, OsString, c_char, c_int, c_void},
    fs, io,
    os::unix::ffi::OsStrExt,
    path::{Component, Path, PathBuf},
    ptr,
    time::Duration,
};

use serde::{Deserialize, Serialize};

use crate::{
    plugin_encoding::{decode_c_chars, decode_wide, encode_wide},
    plugin_loader::Library,
    plugin_worker::{self, WorkerMessages},
};

const WORKER: &str = "--wcx-worker";
const QUICK_TIMEOUT: Duration = Duration::from_secs(30);
const EXTRACT_TIMEOUT: Duration = Duration::from_secs(600);
const MAX_ENTRIES: usize = 50_000;
const MAX_NAME_BYTES: usize = 32 * 1024 * 1024;
const MAX_DEPTH: usize = 64;
const MAX_EXPANDED: u64 = 1 << 40;

pub const PK_OM_LIST: c_int = 0;
pub const PK_OM_EXTRACT: c_int = 1;

pub const PK_SKIP: c_int = 0;
pub const PK_TEST: c_int = 1;
pub const PK_EXTRACT: c_int = 2;

pub const E_SUCCESS: c_int = 0;
pub const E_END_ARCHIVE: c_int = 10;
#[allow(dead_code)]
pub const E_NO_MEMORY: c_int = 11;
#[allow(dead_code)]
pub const E_BAD_DATA: c_int = 12;
#[allow(dead_code)]
pub const E_BAD_ARCHIVE: c_int = 13;
pub const E_UNKNOWN_FORMAT: c_int = 14;
#[allow(dead_code)]
pub const E_EOPEN: c_int = 15;
#[allow(dead_code)]
pub const E_ECREATE: c_int = 16;
#[allow(dead_code)]
pub const E_ECLOSE: c_int = 17;
#[allow(dead_code)]
pub const E_EREAD: c_int = 18;
#[allow(dead_code)]
pub const E_EWRITE: c_int = 19;
#[allow(dead_code)]
pub const E_SMALL_BUF: c_int = 20;
#[allow(dead_code)]
pub const E_EABORTED: c_int = 21;
#[allow(dead_code)]
pub const E_NO_FILES: c_int = 22;
#[allow(dead_code)]
pub const E_TOO_MANY_FILES: c_int = 23;
#[allow(dead_code)]
pub const E_NOT_SUPPORTED: c_int = 24;

#[allow(dead_code)]
pub const PK_CAPS_NEW: c_int = 1;
#[allow(dead_code)]
pub const PK_CAPS_MODIFY: c_int = 2;
#[allow(dead_code)]
pub const PK_CAPS_MULTIPLE: c_int = 4;
#[allow(dead_code)]
pub const PK_CAPS_DELETE: c_int = 8;
#[allow(dead_code)]
pub const PK_CAPS_OPTIONS: c_int = 16;
#[allow(dead_code)]
pub const PK_CAPS_MEMPACK: c_int = 32;
#[allow(dead_code)]
pub const PK_CAPS_BY_CONTENT: c_int = 64;
#[allow(dead_code)]
pub const PK_CAPS_SEARCHTEXT: c_int = 128;
#[allow(dead_code)]
pub const PK_CAPS_HIDE: c_int = 256;
#[allow(dead_code)]
pub const PK_CAPS_ENCRYPT: c_int = 512;

#[repr(C, packed)]
pub struct HeaderData {
    pub arc_name: [c_char; 260],
    pub file_name: [c_char; 260],
    pub flags: c_int,
    pub pack_size: c_int,
    pub unp_size: c_int,
    pub host_os: c_int,
    pub file_crc: c_int,
    pub file_time: c_int,
    pub unp_ver: c_int,
    pub method: c_int,
    pub file_attr: c_int,
    pub cmt_buf: *mut c_char,
    pub cmt_buf_size: c_int,
    pub cmt_size: c_int,
    pub cmt_state: c_int,
}

#[repr(C, packed)]
pub struct HeaderDataEx {
    pub arc_name: [c_char; 1024],
    pub file_name: [c_char; 1024],
    pub flags: c_int,
    pub pack_size: u32,
    pub pack_size_high: u32,
    pub unp_size: u32,
    pub unp_size_high: u32,
    pub host_os: c_int,
    pub file_crc: c_int,
    pub file_time: c_int,
    pub unp_ver: c_int,
    pub method: c_int,
    pub file_attr: c_int,
    pub cmt_buf: *mut c_char,
    pub cmt_buf_size: c_int,
    pub cmt_size: c_int,
    pub cmt_state: c_int,
    pub reserved: [u8; 1024],
}

#[repr(C, packed)]
pub struct HeaderDataExW {
    pub arc_name: [u16; 1024],
    pub file_name: [u16; 1024],
    pub flags: c_int,
    pub pack_size: u32,
    pub pack_size_high: u32,
    pub unp_size: u32,
    pub unp_size_high: u32,
    pub host_os: c_int,
    pub file_crc: c_int,
    pub file_time: c_int,
    pub unp_ver: c_int,
    pub method: c_int,
    pub file_attr: c_int,
    pub cmt_buf: *mut c_char,
    pub cmt_buf_size: c_int,
    pub cmt_size: c_int,
    pub cmt_state: c_int,
    pub reserved: [u8; 1024],
    pub mfile_time: u64,
}

#[repr(C, packed)]
pub struct OpenArchiveData {
    pub arc_name: *mut c_char,
    pub open_mode: c_int,
    pub open_result: c_int,
    pub cmt_buf: *mut c_char,
    pub cmt_buf_size: c_int,
    pub cmt_size: c_int,
    pub cmt_state: c_int,
}

#[repr(C, packed)]
pub struct OpenArchiveDataW {
    pub arc_name: *mut u16,
    pub open_mode: c_int,
    pub open_result: c_int,
    pub cmt_buf: *mut u16,
    pub cmt_buf_size: c_int,
    pub cmt_size: c_int,
    pub cmt_state: c_int,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum EntryKind {
    Regular,
    Directory,
    Unsupported,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub name: PathBuf,
    pub kind: EntryKind,
    pub size: Option<u64>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct WireEntry {
    name: String,
    kind: EntryKind,
    size: Option<u64>,
}

pub fn entry_kind(file_attr: u32, name: &str) -> EntryKind {
    let unix_type = file_attr & 0o170000;
    if unix_type == 0o040000 {
        return EntryKind::Directory;
    }
    if unix_type != 0 {
        return if unix_type == 0o100000 {
            EntryKind::Regular
        } else {
            EntryKind::Unsupported
        };
    }
    if file_attr & 0x10 != 0 || name.ends_with('/') {
        return EntryKind::Directory;
    }
    EntryKind::Regular
}

type OpenArchive = unsafe extern "C" fn(*mut OpenArchiveData) -> *mut c_void;
type OpenArchiveW = unsafe extern "C" fn(*mut OpenArchiveDataW) -> *mut c_void;
type ReadHeader = unsafe extern "C" fn(*mut c_void, *mut HeaderData) -> c_int;
type ReadHeaderEx = unsafe extern "C" fn(*mut c_void, *mut HeaderDataEx) -> c_int;
type ReadHeaderExW = unsafe extern "C" fn(*mut c_void, *mut HeaderDataExW) -> c_int;
type ProcessFile = unsafe extern "C" fn(*mut c_void, c_int, *mut c_char, *mut c_char) -> c_int;
type ProcessFileW = unsafe extern "C" fn(*mut c_void, c_int, *mut u16, *mut u16) -> c_int;
type CloseArchive = unsafe extern "C" fn(*mut c_void) -> c_int;
type CanYouHandleThisFile = unsafe extern "C" fn(*mut c_char) -> c_int;
type CanYouHandleThisFileW = unsafe extern "C" fn(*mut u16) -> c_int;

struct Api {
    open_ansi: Option<OpenArchive>,
    open_wide: Option<OpenArchiveW>,
    read_header: Option<ReadHeader>,
    read_header_ex: Option<ReadHeaderEx>,
    read_header_ex_w: Option<ReadHeaderExW>,
    process_ansi: Option<ProcessFile>,
    process_wide: Option<ProcessFileW>,
    close: CloseArchive,
    can_handle_ansi: Option<CanYouHandleThisFile>,
    can_handle_wide: Option<CanYouHandleThisFileW>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ApiMode {
    Ansi,
    Wide,
}

impl Api {
    fn load(library: &Library) -> Result<Self, String> {
        unsafe {
            let close = library
                .symbol::<CloseArchive>(c"CloseArchive")
                .ok_or_else(|| {
                    crate::tr!("В библиотеке отсутствует функция CloseArchive.").to_owned()
                })?;
            Ok(Self {
                open_ansi: library.symbol(c"OpenArchive"),
                open_wide: library.symbol(c"OpenArchiveW"),
                read_header: library.symbol(c"ReadHeader"),
                read_header_ex: library.symbol(c"ReadHeaderEx"),
                read_header_ex_w: library.symbol(c"ReadHeaderExW"),
                process_ansi: library.symbol(c"ProcessFile"),
                process_wide: library.symbol(c"ProcessFileW"),
                close,
                can_handle_ansi: library.symbol(c"CanYouHandleThisFile"),
                can_handle_wide: library.symbol(c"CanYouHandleThisFileW"),
            })
        }
    }

    fn mode(&self) -> Result<ApiMode, String> {
        if self.open_wide.is_some()
            && self.read_header_ex_w.is_some()
            && self.process_wide.is_some()
        {
            return Ok(ApiMode::Wide);
        }
        if self.open_ansi.is_some()
            && (self.read_header.is_some() || self.read_header_ex.is_some())
            && self.process_ansi.is_some()
        {
            return Ok(ApiMode::Ansi);
        }
        Err(crate::tr!("В библиотеке отсутствуют обязательные функции WCX.").into())
    }
}

struct ArchiveHandle<'a> {
    handle: *mut c_void,
    api: &'a Api,
}

impl Drop for ArchiveHandle<'_> {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            unsafe {
                (self.api.close)(self.handle);
            }
        }
    }
}

fn open_archive<'a>(api: &'a Api, path: &Path, mode: c_int) -> Result<ArchiveHandle<'a>, String> {
    match api.mode()? {
        ApiMode::Wide => {
            let mut encoded = wide_string(path.as_os_str())?;
            let mut data = OpenArchiveDataW {
                arc_name: encoded.as_mut_ptr(),
                open_mode: mode,
                open_result: E_SUCCESS,
                cmt_buf: ptr::null_mut(),
                cmt_buf_size: 0,
                cmt_size: 0,
                cmt_state: 0,
            };
            let handle = unsafe { (api.open_wide.expect("checked wide mode"))(&mut data) };
            if handle.is_null() || data.open_result != E_SUCCESS {
                return Err(wcx_error(if data.open_result == E_SUCCESS {
                    E_UNKNOWN_FORMAT
                } else {
                    data.open_result
                }));
            }
            Ok(ArchiveHandle { handle, api })
        }
        ApiMode::Ansi => {
            let encoded =
                CString::new(path.as_os_str().as_bytes()).map_err(|error| error.to_string())?;
            let mut data = OpenArchiveData {
                arc_name: encoded.as_ptr().cast_mut(),
                open_mode: mode,
                open_result: E_SUCCESS,
                cmt_buf: ptr::null_mut(),
                cmt_buf_size: 0,
                cmt_size: 0,
                cmt_state: 0,
            };
            let handle = unsafe { (api.open_ansi.expect("checked ansi mode"))(&mut data) };
            if handle.is_null() || data.open_result != E_SUCCESS {
                return Err(wcx_error(if data.open_result == E_SUCCESS {
                    E_UNKNOWN_FORMAT
                } else {
                    data.open_result
                }));
            }
            Ok(ArchiveHandle { handle, api })
        }
    }
}

fn next_header(api: &Api, handle: &ArchiveHandle<'_>) -> Result<Option<Entry>, String> {
    match api.mode()? {
        ApiMode::Wide => {
            let mut header = std::mem::MaybeUninit::<HeaderDataExW>::zeroed();
            let code = unsafe {
                (api.read_header_ex_w.expect("checked wide mode"))(
                    handle.handle,
                    header.as_mut_ptr(),
                )
            };
            if code == E_END_ARCHIVE {
                return Ok(None);
            }
            if code != E_SUCCESS {
                return Err(wcx_error(code));
            }
            let header = unsafe { header.assume_init() };
            let file_name = header.file_name;
            let file_attr = header.file_attr;
            let size = combine_size(header.unp_size, header.unp_size_high);
            Ok(Some(header_entry(
                decode_wide(&file_name),
                file_attr as u32,
                size,
            )))
        }
        ApiMode::Ansi => {
            if let Some(read) = api.read_header_ex {
                let mut header = std::mem::MaybeUninit::<HeaderDataEx>::zeroed();
                let code = unsafe { read(handle.handle, header.as_mut_ptr()) };
                if code == E_END_ARCHIVE {
                    return Ok(None);
                }
                if code != E_SUCCESS {
                    return Err(wcx_error(code));
                }
                let header = unsafe { header.assume_init() };
                let file_name = header.file_name;
                let file_attr = header.file_attr;
                let size = combine_size(header.unp_size, header.unp_size_high);
                Ok(Some(header_entry(
                    decode_c_chars(&file_name),
                    file_attr as u32,
                    size,
                )))
            } else {
                let mut header = std::mem::MaybeUninit::<HeaderData>::zeroed();
                let code = unsafe {
                    (api.read_header.expect("checked ansi mode"))(
                        handle.handle,
                        header.as_mut_ptr(),
                    )
                };
                if code == E_END_ARCHIVE {
                    return Ok(None);
                }
                if code != E_SUCCESS {
                    return Err(wcx_error(code));
                }
                let header = unsafe { header.assume_init() };
                let file_name = header.file_name;
                let file_attr = header.file_attr;
                let unp_size = header.unp_size;
                Ok(Some(header_entry(
                    decode_c_chars(&file_name),
                    file_attr as u32,
                    (unp_size >= 0).then_some(unp_size as u64),
                )))
            }
        }
    }
}

fn header_entry(name: String, file_attr: u32, size: Option<u64>) -> Entry {
    let kind = entry_kind(file_attr, &name);
    Entry {
        name: PathBuf::from(name),
        kind,
        size,
    }
}

fn combine_size(low: u32, high: u32) -> Option<u64> {
    Some((u64::from(high) << 32) | u64::from(low))
}

fn process_file(
    api: &Api,
    handle: &ArchiveHandle<'_>,
    operation: c_int,
    destination: Option<&Path>,
) -> Result<(), String> {
    let code = match api.mode()? {
        ApiMode::Wide => {
            let mut encoded = destination
                .map(|path| wide_string(path.as_os_str()))
                .transpose()?;
            let pointer = encoded
                .as_mut()
                .map_or(ptr::null_mut(), |value: &mut Vec<u16>| value.as_mut_ptr());
            unsafe {
                (api.process_wide.expect("checked wide mode"))(
                    handle.handle,
                    operation,
                    ptr::null_mut(),
                    pointer,
                )
            }
        }
        ApiMode::Ansi => {
            let mut encoded = destination
                .map(|path| CString::new(path.as_os_str().as_bytes()))
                .transpose()
                .map_err(|error| error.to_string())?;
            let pointer = encoded
                .as_mut()
                .map_or(ptr::null_mut(), |value: &mut CString| {
                    value.as_ptr().cast_mut()
                });
            unsafe {
                (api.process_ansi.expect("checked ansi mode"))(
                    handle.handle,
                    operation,
                    ptr::null_mut(),
                    pointer,
                )
            }
        }
    };
    if code == E_SUCCESS {
        Ok(())
    } else {
        Err(wcx_error(code))
    }
}

fn wide_string(value: &OsStr) -> Result<Vec<u16>, String> {
    let text = value.to_str().ok_or_else(|| {
        crate::tr!("WCX-плагин получил путь в неподдерживаемой кодировке.").to_owned()
    })?;
    encode_wide(
        text,
        None,
        crate::tr!("WCX-плагин получил путь в неподдерживаемой кодировке."),
    )
}

fn wcx_error(code: c_int) -> String {
    let reason = match code {
        11 => "недостаточно памяти",
        12 => "повреждённые данные",
        13 => "ошибка целостности архива",
        14 => "неизвестный формат архива",
        15 => "не удалось открыть файл",
        16 => "не удалось создать файл",
        17 => "не удалось закрыть архив",
        18 => "ошибка чтения",
        19 => "ошибка записи",
        20 => "слишком мал буфер",
        21 => "операция прервана",
        22 => "файлы не найдены",
        23 => "слишком много файлов",
        24 => "операция не поддерживается",
        _ => "неизвестная ошибка",
    };
    crate::trf!(
        "Ошибка WCX: {reason} (код {code}).",
        reason = reason,
        code = code
    )
}

fn validate_archive_name(name: &Path) -> Result<PathBuf, String> {
    let bytes = name.as_os_str().as_bytes();
    if bytes.is_empty() || bytes.len() > 4095 || bytes.contains(&b'\\') {
        return Err(crate::tr!("Недопустимое имя внутри архива.").into());
    }
    let mut result = PathBuf::new();
    for (depth, component) in name.components().enumerate() {
        match component {
            Component::Normal(value)
                if depth < MAX_DEPTH
                    && value.len() <= 255
                    && value.as_bytes().get(1) != Some(&b':') =>
            {
                result.push(value);
            }
            _ => return Err(crate::tr!("Недопустимый путь внутри архива.").into()),
        }
    }
    Ok(result)
}

fn validate_member(member: &Path) -> Result<PathBuf, String> {
    if member.as_os_str().is_empty() {
        return Ok(PathBuf::new());
    }
    validate_archive_name(member)
}

pub fn native_list(plugin: &Path, archive: &Path) -> Result<Vec<Entry>, String> {
    let library = Library::open(plugin, crate::tr!("Не удалось открыть WCX-плагин."))?;
    let api = Api::load(&library)?;
    api.mode()?;
    let handle = open_archive(&api, archive, PK_OM_LIST)?;
    let mut entries = Vec::new();
    let mut name_bytes = 0;
    while let Some(mut entry) = next_header(&api, &handle)? {
        process_file(&api, &handle, PK_SKIP, None)?;
        entry.name = validate_archive_name(&entry.name)?;
        name_bytes += entry.name.as_os_str().len();
        entries.push(entry);
        if entries.len() > MAX_ENTRIES || name_bytes > MAX_NAME_BYTES {
            return Err(crate::tr!("Список объектов архива слишком велик.").into());
        }
    }
    Ok(entries)
}

pub fn native_verify(plugin: &Path, archive: &Path) -> Result<(), String> {
    let library = Library::open(plugin, crate::tr!("Не удалось открыть WCX-плагин."))?;
    let api = Api::load(&library)?;
    api.mode()?;
    let handle = open_archive(&api, archive, PK_OM_LIST)?;
    while let Some(entry) = next_header(&api, &handle)? {
        validate_archive_name(&entry.name)?;
        let operation = if entry.kind == EntryKind::Directory {
            PK_SKIP
        } else {
            PK_TEST
        };
        process_file(&api, &handle, operation, None)?;
    }
    Ok(())
}

pub fn native_extract(
    plugin: &Path,
    archive: &Path,
    destination: &Path,
    member: &Path,
    cancelled: &dyn Fn() -> bool,
) -> Result<(), String> {
    let member = validate_member(member)?;
    let entries = native_list(plugin, archive)?;
    let selected = entries
        .iter()
        .find(|entry| entry.name == member)
        .map(|entry| entry.kind);
    let root_kind = if member.as_os_str().is_empty() {
        None
    } else {
        Some(selected.ok_or_else(|| crate::tr!("Файл не найден в архиве.").to_owned())?)
    };
    if matches!(root_kind, Some(EntryKind::Unsupported)) {
        return Err(crate::tr!("Ссылки и специальные файлы из архивов не извлекаются.").into());
    }

    let library = Library::open(plugin, crate::tr!("Не удалось открыть WCX-плагин."))?;
    let api = Api::load(&library)?;
    api.mode()?;
    let handle = open_archive(&api, archive, PK_OM_EXTRACT)?;
    let mut extracted = 0_u64;
    while let Some(entry) = next_header(&api, &handle)? {
        if cancelled() {
            return Err(crate::tr!("Операция прервана.").into());
        }
        let name = validate_archive_name(&entry.name)?;
        let selected_entry = if member.as_os_str().is_empty() {
            Some(name.as_path())
        } else if name == member || name.starts_with(&member) {
            Some(name.strip_prefix(&member).unwrap_or_else(|_| Path::new("")))
        } else {
            None
        };
        let Some(relative) = selected_entry else {
            process_file(&api, &handle, PK_SKIP, None)?;
            continue;
        };
        if entry.kind == EntryKind::Unsupported {
            let _ = process_file(&api, &handle, PK_SKIP, None);
            return Err(crate::tr!("Ссылки и специальные файлы из архивов не извлекаются.").into());
        }
        let target = if relative.as_os_str().is_empty() {
            destination.to_owned()
        } else {
            destination.join(relative)
        };
        if entry.kind == EntryKind::Directory {
            fs::create_dir_all(&target).map_err(|error| error.to_string())?;
            process_file(&api, &handle, PK_SKIP, None)?;
            continue;
        }
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        }
        match fs::symlink_metadata(&target) {
            Ok(_) => {
                let _ = process_file(&api, &handle, PK_SKIP, None);
                return Err(crate::tr!("Цель извлечения уже существует.").into());
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.to_string()),
        }
        process_file(&api, &handle, PK_EXTRACT, Some(&target))?;
        let metadata = fs::symlink_metadata(&target).map_err(|error| {
            crate::trf!(
                "WCX-плагин не создал извлечённый файл: {error}",
                error = error
            )
        })?;
        if !metadata.is_file() || metadata.file_type().is_symlink() {
            return Err(crate::tr!("WCX-плагин создал недопустимый объект.").into());
        }
        if entry.size.is_some_and(|size| size != metadata.len()) {
            return Err(crate::tr!("Размер извлечённого файла не совпал с заголовком.").into());
        }
        extracted = extracted
            .checked_add(metadata.len())
            .filter(|total| *total <= MAX_EXPANDED)
            .ok_or_else(|| {
                crate::tr!("Архив превышает допустимый размер распаковки.").to_owned()
            })?;
    }
    let _ = extracted;
    Ok(())
}

pub fn native_can_handle(plugin: &Path, archive: &Path) -> Result<Option<bool>, String> {
    let library = Library::open(plugin, crate::tr!("Не удалось открыть WCX-плагин."))?;
    let api = Api::load(&library)?;
    if let Some(can_handle) = api.can_handle_wide {
        let mut encoded = wide_string(archive.as_os_str())?;
        return Ok(Some(unsafe { can_handle(encoded.as_mut_ptr()) } != 0));
    }
    if let Some(can_handle) = api.can_handle_ansi {
        let encoded =
            CString::new(archive.as_os_str().as_bytes()).map_err(|error| error.to_string())?;
        return Ok(Some(
            unsafe { can_handle(encoded.as_ptr().cast_mut()) } != 0,
        ));
    }
    Ok(None)
}

pub fn list(
    plugin: &Path,
    archive: &Path,
    cancel: &dyn Fn() -> bool,
) -> Result<Vec<Entry>, String> {
    let reply = run_worker(plugin, "list", archive, None, None, cancel, QUICK_TIMEOUT)?;
    let wire: Vec<WireEntry> = serde_json::from_str(&reply).map_err(|error| {
        crate::trf!(
            "WCX-плагин вернул некорректный список: {error}",
            error = error
        )
    })?;
    Ok(wire
        .into_iter()
        .map(|entry| Entry {
            name: PathBuf::from(entry.name),
            kind: entry.kind,
            size: entry.size,
        })
        .collect())
}

pub fn verify(plugin: &Path, archive: &Path, cancel: &dyn Fn() -> bool) -> Result<(), String> {
    run_worker(plugin, "verify", archive, None, None, cancel, QUICK_TIMEOUT).map(|_| ())
}

pub fn extract(
    plugin: &Path,
    archive: &Path,
    member: &Path,
    destination: &Path,
    cancel: &dyn Fn() -> bool,
) -> Result<(), String> {
    run_worker(
        plugin,
        "extract",
        archive,
        Some(member),
        Some(destination),
        cancel,
        EXTRACT_TIMEOUT,
    )
    .map(|_| ())
}

pub fn can_handle(plugin: &Path, archive: &Path) -> Result<Option<bool>, String> {
    let reply = run_worker(
        plugin,
        "can-handle",
        archive,
        None,
        None,
        &|| false,
        QUICK_TIMEOUT,
    )?;
    match reply.as_str() {
        "yes" => Ok(Some(true)),
        "no" => Ok(Some(false)),
        "unsupported" => Ok(None),
        _ => Err(crate::tr!("WCX-плагин вернул некорректный ответ.").into()),
    }
}

fn run_worker(
    plugin: &Path,
    operation: &str,
    archive: &Path,
    member: Option<&Path>,
    destination: Option<&Path>,
    cancel: &dyn Fn() -> bool,
    timeout: Duration,
) -> Result<String, String> {
    let mut args = vec![
        OsString::from(operation),
        plugin.as_os_str().to_owned(),
        archive.as_os_str().to_owned(),
    ];
    if let Some(member) = member {
        args.push(member.as_os_str().to_owned());
    }
    if let Some(destination) = destination {
        args.push(destination.as_os_str().to_owned());
    }
    plugin_worker::run_worker(
        ".ar4y-wcx-",
        WORKER,
        &args,
        timeout,
        Some(cancel),
        WorkerMessages {
            create_dir: crate::tr!("Не удалось создать временную папку WCX: {error}"),
            spawn: crate::tr!("Не удалось запустить WCX-плагин: {error}"),
            timeout: crate::tr!("WCX-плагин не ответил вовремя."),
            cancelled: crate::tr!("Операция прервана."),
            failed: crate::tr!("Сбой WCX-плагина ({status})."),
            invalid_response: crate::tr!("WCX-плагин вернул некорректный ответ."),
        },
        |value| Ok(value.to_owned()),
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
        let plugin = PathBuf::from(args.next().ok_or("Missing plugin")?);
        let archive = PathBuf::from(args.next().ok_or("Missing archive")?);
        let result_path = args.next().map(PathBuf::from);
        let reply = match operation.as_str() {
            "list" => {
                let entries = native_list(&plugin, &archive)?
                    .into_iter()
                    .map(|entry| WireEntry {
                        name: entry.name.to_string_lossy().into_owned(),
                        kind: entry.kind,
                        size: entry.size,
                    })
                    .collect::<Vec<_>>();
                serde_json::to_string(&entries).map_err(|error| error.to_string())?
            }
            "verify" => {
                native_verify(&plugin, &archive)?;
                String::new()
            }
            "can-handle" => match native_can_handle(&plugin, &archive)? {
                Some(true) => "yes",
                Some(false) => "no",
                None => "unsupported",
            }
            .into(),
            "extract" => {
                let member = PathBuf::from(args.next().ok_or("Missing member")?);
                let destination = PathBuf::from(args.next().ok_or("Missing destination")?);
                native_extract(&plugin, &archive, &destination, &member, &|| false)?;
                String::new()
            }
            _ => return Err("Unknown WCX operation".into()),
        };
        let result_path = result_path.ok_or("Missing result path")?;
        fs::write(&result_path, format!("ok\n{reply}")).map_err(|error| error.to_string())?;
        Ok::<(), String>(())
    })();
    if let Err(error) = result {
        if let Some(path) = std::env::args_os().nth(5) {
            let path = PathBuf::from(path);
            let _ = fs::write(path, format!("error\n{error}"));
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::plugin_encoding::decode_ansi;
    use std::mem::{offset_of, size_of};

    #[test]
    fn wcx_abi_layout_matches_double_commander_linux_sdk() {
        assert_eq!(size_of::<HeaderData>(), 576);
        assert_eq!(offset_of!(HeaderData, cmt_buf), 556);
        assert_eq!(size_of::<HeaderDataEx>(), 3136);
        assert_eq!(offset_of!(HeaderDataEx, cmt_buf), 2092);
        assert_eq!(offset_of!(HeaderDataEx, reserved), 2112);
        assert_eq!(size_of::<HeaderDataExW>(), 5192);
        assert_eq!(offset_of!(HeaderDataExW, cmt_buf), 4140);
        assert_eq!(offset_of!(HeaderDataExW, mfile_time), 5184);
        assert_eq!(size_of::<OpenArchiveData>(), 36);
        assert_eq!(offset_of!(OpenArchiveData, open_result), 12);
        assert_eq!(offset_of!(OpenArchiveData, cmt_buf), 16);
        assert_eq!(size_of::<OpenArchiveDataW>(), 36);
        assert_eq!(offset_of!(OpenArchiveDataW, open_result), 12);
        assert_eq!(offset_of!(OpenArchiveDataW, cmt_buf), 16);
    }

    #[test]
    fn capability_bits_and_entry_kinds_follow_wcx_rules() {
        assert_eq!(PK_CAPS_NEW, 1);
        assert_eq!(PK_CAPS_BY_CONTENT, 64);
        assert_eq!(PK_CAPS_ENCRYPT, 512);
        assert_eq!(entry_kind(0o040755, "folder"), EntryKind::Directory);
        assert_eq!(entry_kind(0x10, "folder"), EntryKind::Directory);
        assert_eq!(entry_kind(0, "folder/"), EntryKind::Directory);
        assert_eq!(entry_kind(0o100644, "file"), EntryKind::Regular);
        assert_eq!(entry_kind(0, "file"), EntryKind::Regular);
        assert_eq!(entry_kind(0o120777, "link"), EntryKind::Unsupported);
    }

    #[test]
    fn decodes_nul_terminated_ansi_and_utf16_names() {
        let ansi = [b'f', b'i', b'l', b'e', 0, b'x'];
        assert_eq!(decode_ansi(&ansi), "file");
        let wide = [b'f' as u16, b'i' as u16, 0, b'x' as u16];
        assert_eq!(decode_wide(&wide), "fi");
        let unicode = [0x41a, 0x43e, 0x43c, 0];
        assert_eq!(decode_wide(&unicode), "Ком");
    }

    #[test]
    fn fixture_lists_tests_extracts_and_rejects_traversal() -> Result<(), String> {
        let Some(plugin) = compile_fixture()? else {
            return Ok(());
        };
        let root = tempfile::tempdir().map_err(|error| error.to_string())?;
        let archive = root.path().join("fixture.wcx");
        std::fs::write(&archive, b"Gfixture").map_err(|error| error.to_string())?;

        let entries = native_list(&plugin, &archive).map_err(|error| error.to_string())?;
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].name, std::path::Path::new("tree"));
        assert_eq!(entries[0].kind, EntryKind::Directory);
        assert_eq!(entries[1].name, std::path::Path::new("tree/hello.txt"));
        assert_eq!(entries[1].kind, EntryKind::Regular);
        assert_eq!(entries[1].size, Some(7));
        native_verify(&plugin, &archive).map_err(|error| error.to_string())?;

        let destination = root.path().join("out");
        std::fs::create_dir(&destination).map_err(|error| error.to_string())?;
        native_extract(
            &plugin,
            &archive,
            &destination,
            std::path::Path::new("tree"),
            &|| false,
        )
        .map_err(|error| error.to_string())?;
        assert_eq!(
            std::fs::read(destination.join("hello.txt")).map_err(|error| error.to_string())?,
            b"fixture"
        );

        std::fs::write(&archive, b"Tfixture").map_err(|error| error.to_string())?;
        assert!(native_verify(&plugin, &archive).is_err());

        std::fs::write(&archive, b"Efixture").map_err(|error| error.to_string())?;
        assert!(native_list(&plugin, &archive).is_err());
        let malicious = root.path().join("malicious");
        std::fs::create_dir(&malicious).map_err(|error| error.to_string())?;
        assert!(
            native_extract(
                &plugin,
                &archive,
                &malicious,
                std::path::Path::new(""),
                &|| false,
            )
            .is_err()
        );
        assert!(!root.path().join("outside.txt").exists());
        Ok(())
    }

    fn compile_fixture() -> Result<Option<std::path::PathBuf>, String> {
        let root = tempfile::tempdir().map_err(|error| error.to_string())?;
        let source = root.path().join("wcx_fixture.c");
        let library = root.path().join("wcx_fixture.so");
        std::fs::write(&source, FIXTURE_SOURCE).map_err(|error| error.to_string())?;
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
        let path = root.keep().join("wcx_fixture.so");
        Ok(Some(path))
    }

    const FIXTURE_SOURCE: &str = r#"
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

typedef struct __attribute__((packed)) {
    char ArcName[260];
    char FileName[260];
    int Flags, PackSize, UnpSize, HostOS, FileCRC, FileTime, UnpVer, Method, FileAttr;
    char *CmtBuf;
    int CmtBufSize, CmtSize, CmtState;
} tHeaderData;
typedef struct __attribute__((packed)) {
    char ArcName[1024];
    char FileName[1024];
    int Flags;
    unsigned int PackSize, PackSizeHigh, UnpSize, UnpSizeHigh;
    int HostOS, FileCRC, FileTime, UnpVer, Method, FileAttr;
    char *CmtBuf;
    int CmtBufSize, CmtSize, CmtState;
    char Reserved[1024];
} tHeaderDataEx;
typedef struct __attribute__((packed)) {
    uint16_t ArcName[1024];
    uint16_t FileName[1024];
    int Flags;
    unsigned int PackSize, PackSizeHigh, UnpSize, UnpSizeHigh;
    int HostOS, FileCRC, FileTime, UnpVer, Method, FileAttr;
    char *CmtBuf;
    int CmtBufSize, CmtSize, CmtState;
    char Reserved[1024];
    uint64_t MfileTime;
} tHeaderDataExW;
typedef struct __attribute__((packed)) {
    char *ArcName;
    int OpenMode, OpenResult;
    char *CmtBuf;
    int CmtBufSize, CmtSize, CmtState;
} tOpenArchiveData;
typedef struct __attribute__((packed)) {
    uint16_t *ArcName;
    int OpenMode, OpenResult;
    uint16_t *CmtBuf;
    int CmtBufSize, CmtSize, CmtState;
} tOpenArchiveDataW;

typedef struct {
    int index;
    int evil;
    int broken;
} State;

static void put_ascii(char *dst, const char *src) {
    strncpy(dst, src, 1023);
}
static void put_wide(uint16_t *dst, const char *src) {
    size_t i = 0;
    for (; src[i] && i < 1023; ++i) dst[i] = (uint16_t)(unsigned char)src[i];
    dst[i] = 0;
}
static State *open_common(const char *path, int mode) {
    (void)mode;
    State *state = (State *)calloc(1, sizeof(State));
    FILE *file = fopen(path, "rb");
    if (file) {
        int c = fgetc(file);
        state->evil = c == 'E';
        state->broken = c == 'T';
        fclose(file);
    }
    return state;
}
void *OpenArchive(tOpenArchiveData *data) {
    State *state = open_common(data->ArcName, data->OpenMode);
    data->OpenResult = 0;
    return state;
}
void *OpenArchiveW(tOpenArchiveDataW *data) {
    char path[1024];
    int i = 0;
    for (; data->ArcName[i] && i < 1023; ++i) path[i] = (char)data->ArcName[i];
    path[i] = 0;
    State *state = open_common(path, data->OpenMode);
    data->OpenResult = 0;
    return state;
}
static int fill(int index, char *name, int *size, int *attr) {
    if (index == 0) { strcpy(name, "tree/"); *size = 0; *attr = 0040755; return 1; }
    if (index == 1) { strcpy(name, "tree/hello.txt"); *size = 7; *attr = 0100644; return 1; }
    if (index == 2) { strcpy(name, "tree/empty/"); *size = 0; *attr = 0040755; return 1; }
    return 0;
}
int ReadHeaderEx(void *handle, tHeaderDataEx *header) {
    State *state = (State *)handle;
    if (state->evil && state->index == 3) {
        memset(header, 0, sizeof(*header));
        strcpy(header->FileName, "../outside.txt");
        header->UnpSize = 3;
        header->FileAttr = 0100644;
        state->index++;
        return 0;
    }
    char name[1024]; int size, attr;
    if (!fill(state->index, name, &size, &attr)) return 10;
    memset(header, 0, sizeof(*header));
    put_ascii(header->FileName, name);
    header->UnpSize = (unsigned int)size;
    header->FileAttr = attr;
    state->index++;
    return 0;
}
int ReadHeaderExW(void *handle, tHeaderDataExW *header) {
    State *state = (State *)handle;
    if (state->evil && state->index == 3) {
        memset(header, 0, sizeof(*header));
        put_wide(header->FileName, "../outside.txt");
        header->UnpSize = 3;
        header->FileAttr = 0100644;
        state->index++;
        return 0;
    }
    char name[1024]; int size, attr;
    if (!fill(state->index, name, &size, &attr)) return 10;
    memset(header, 0, sizeof(*header));
    put_wide(header->FileName, name);
    header->UnpSize = (unsigned int)size;
    header->FileAttr = attr;
    state->index++;
    return 0;
}
static int process_common(State *state, int operation, const char *dest) {
    if (state->index == 2 && operation == 1 && state->broken) return 13;
    if (state->index == 2 && operation == 2) {
        FILE *file = fopen(dest, "wb");
        if (!file) return 16;
        fwrite("fixture", 1, 7, file);
        fclose(file);
    }
    return 0;
}
int ProcessFile(void *handle, int operation, char *dest_path, char *dest_name) {
    (void)dest_path;
    return process_common((State *)handle, operation, dest_name);
}
int ProcessFileW(void *handle, int operation, uint16_t *dest_path, uint16_t *dest_name) {
    (void)dest_path;
    char path[4096]; int i = 0;
    if (dest_name) for (; dest_name[i] && i < 4095; ++i) path[i] = (char)dest_name[i];
    path[i] = 0;
    return process_common((State *)handle, operation, path);
}
int CloseArchive(void *handle) { free(handle); return 0; }
int GetPackerCaps(void) { return 1 | 4 | 64; }
int CanYouHandleThisFile(char *path) {
    size_t len = strlen(path);
    return len >= 4 && strcmp(path + len - 4, ".wcx") == 0;
}
"#;
}
