use rustix::fs::{self as rx, Mode, OFlags};
use std::{
    ffi::OsStr,
    fs::{self, File, FileTimes},
    io,
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::Path,
};

use super::{FileIdentity, transfer::source_changed};

pub const COMMENT_LIMIT: usize = 4096;
const COMMENT: &str = "user.ar4ycommander.comment";
const LABEL_LIMIT: usize = 7;
const LABEL: &str = "user.ar4ycommander.label";

fn comment_file(path: &Path, identity: FileIdentity) -> io::Result<File> {
    identity.verify(path)?;
    let metadata = fs::symlink_metadata(path)?;
    if !metadata.is_file() && !metadata.is_dir() {
        return Err(io::Error::other(crate::tr!(
            "Комментарии доступны для файлов и папок."
        )));
    }
    let fd = rx::open(
        path,
        OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
        Mode::empty(),
    )?;
    let file = File::from(fd);
    if FileIdentity::from_metadata(&file.metadata()?) != identity {
        return Err(io::Error::other(crate::tr!(
            "Объект изменился. Выберите его заново."
        )));
    }
    Ok(file)
}

pub fn read_comment(path: &Path, identity: FileIdentity) -> io::Result<String> {
    let file = comment_file(path, identity)?;
    let mut bytes = [0; COMMENT_LIMIT];
    match rx::fgetxattr(file, COMMENT, &mut bytes[..]) {
        Ok(size) => String::from_utf8(bytes[..size].to_vec()).map_err(io::Error::other),
        Err(rustix::io::Errno::NODATA) => Ok(String::new()),
        Err(error) => Err(error.into()),
    }
}

pub fn write_comment(path: &Path, identity: FileIdentity, text: &str) -> io::Result<()> {
    if text.len() > COMMENT_LIMIT {
        return Err(io::Error::other(crate::tr!(
            "Комментарий превышает 4096 байт."
        )));
    }
    let file = comment_file(path, identity)?;
    if text.is_empty() {
        match rx::fremovexattr(file, COMMENT) {
            Ok(()) | Err(rustix::io::Errno::NODATA) => Ok(()),
            Err(error) => Err(error.into()),
        }
    } else {
        rx::fsetxattr(file, COMMENT, text.as_bytes(), rx::XattrFlags::empty())?;
        Ok(())
    }
}

/// Accepts `#RRGGBB` (and the convenient `RRGGBB` spelling) and returns the
/// canonical upper-case representation stored in the extended attribute.
pub fn normalize_label(value: &str) -> Option<String> {
    let value = value.trim();
    let hex = value.strip_prefix('#').unwrap_or(value);
    if hex.len() != 6 || !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    Some(format!("#{}", hex.to_ascii_uppercase()))
}

pub(super) fn label_errno(error: rustix::io::Errno) -> io::Error {
    if matches!(
        error,
        rustix::io::Errno::OPNOTSUPP | rustix::io::Errno::NOSYS
    ) {
        io::Error::new(
            io::ErrorKind::Unsupported,
            crate::tr!("Файловая система не поддерживает цветовые метки."),
        )
    } else {
        error.into()
    }
}

pub fn read_label(path: &Path, identity: FileIdentity) -> io::Result<Option<String>> {
    let file = comment_file(path, identity)?;
    let mut bytes = [0; LABEL_LIMIT];
    match rx::fgetxattr(file, LABEL, &mut bytes[..]) {
        Ok(size) => Ok(std::str::from_utf8(&bytes[..size])
            .ok()
            .and_then(normalize_label)),
        Err(
            rustix::io::Errno::NODATA | rustix::io::Errno::OPNOTSUPP | rustix::io::Errno::NOSYS,
        ) => Ok(None),
        Err(error) => Err(label_errno(error)),
    }
}

pub(crate) fn read_label_path(path: &Path) -> Option<String> {
    let mut bytes = [0; LABEL_LIMIT];
    let size = rx::lgetxattr(path, LABEL, &mut bytes[..]).ok()?;
    std::str::from_utf8(&bytes[..size])
        .ok()
        .and_then(normalize_label)
}

pub fn write_label(path: &Path, identity: FileIdentity, color: &str) -> io::Result<()> {
    let label = if color.trim().is_empty() {
        None
    } else {
        Some(normalize_label(color).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                crate::tr!("Введите цвет в формате #RRGGBB."),
            )
        })?)
    };
    let file = comment_file(path, identity)?;
    if let Some(label) = label {
        rx::fsetxattr(file, LABEL, label.as_bytes(), rx::XattrFlags::empty()).map_err(label_errno)
    } else {
        match rx::fremovexattr(file, LABEL) {
            Ok(()) | Err(rustix::io::Errno::NODATA) => Ok(()),
            Err(error) => Err(label_errno(error)),
        }
    }
}

fn xattr_names(file: &File) -> io::Result<Vec<u8>> {
    match rx::flistxattr_query(file) {
        Ok(0) | Err(rustix::io::Errno::OPNOTSUPP | rustix::io::Errno::NOSYS) => Ok(Vec::new()),
        Ok(size) => {
            let mut names = vec![0; size];
            let used = rx::flistxattr(file, &mut names[..])?;
            names.truncate(used);
            Ok(names)
        }
        Err(error) => Err(error.into()),
    }
}

fn posix_acl(name: &[u8]) -> bool {
    matches!(
        name,
        b"system.posix_acl_access" | b"system.posix_acl_default"
    )
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum MetadataMode {
    Copy,
    CrossDeviceMove,
}

fn has_xattr(names: &[u8], wanted: &[u8]) -> bool {
    names.split(|&byte| byte == 0).any(|name| name == wanted)
}

pub(super) fn preserve_metadata(
    source: &File,
    target: &File,
    metadata: &fs::Metadata,
    mode: MetadataMode,
) -> io::Result<()> {
    let names = xattr_names(source)?;
    let mut desired_mode = metadata.mode() & 0o7777;
    // Do not recreate privileged file capabilities or set-id executables in a
    // different security context. F6 refuses such objects; F5 copies the data
    // and drops the privilege bits without ever reproducing them.
    let privileged = (!metadata.is_dir() && desired_mode & 0o6000 != 0)
        || has_xattr(&names, b"security.capability");
    if privileged {
        if mode == MetadataMode::CrossDeviceMove {
            return Err(io::Error::other(crate::tr!(
                "Нельзя безопасно перенести файл с привилегиями между томами. Исходник не изменён."
            )));
        }
        desired_mode &= !0o6000;
    }
    let existing = target.metadata()?;
    if existing.uid() != metadata.uid() || existing.gid() != metadata.gid() {
        match rx::fchown(
            target,
            Some(rx::Uid::from_raw(metadata.uid())),
            Some(rx::Gid::from_raw(metadata.gid())),
        ) {
            Ok(()) => {}
            Err(rustix::io::Errno::PERM | rustix::io::Errno::ACCESS)
                if mode == MetadataMode::Copy => {}
            Err(error) => return Err(error.into()),
        }
    }
    if target.metadata()?.mode() & 0o7777 != desired_mode {
        rx::fchmod(target, Mode::from_bits_truncate(desired_mode))?;
    }
    // Remove any default or access ACL inherited from the destination's parent.
    let destination_names = xattr_names(target)?;
    for name in destination_names
        .split(|&byte| byte == 0)
        .filter(|name| posix_acl(name))
    {
        if !has_xattr(&names, name) {
            rx::fremovexattr(target, OsStr::from_bytes(name))?;
        }
    }
    for name in names
        .split(|&byte| byte == 0)
        .filter(|name| name.starts_with(b"user.") || posix_acl(name))
    {
        let name = OsStr::from_bytes(name);
        let len = rx::fgetxattr_query(source, name)?;
        let mut value = vec![0; len];
        let used = rx::fgetxattr(source, name, &mut value[..])?;
        if used != len {
            return Err(source_changed());
        }
        rx::fsetxattr(target, name, &value, rx::XattrFlags::empty())?;
    }
    let actual = target.metadata()?;
    if actual.mode() & 0o7777 != desired_mode
        || (mode == MetadataMode::CrossDeviceMove
            && (actual.uid() != metadata.uid() || actual.gid() != metadata.gid()))
    {
        return Err(io::Error::other(crate::tr!(
            "Том назначения не сохранил права или владельца. Операция отменена."
        )));
    }
    let times = FileTimes::new()
        .set_accessed(metadata.accessed()?)
        .set_modified(metadata.modified()?);
    match target.set_times(times) {
        Ok(()) => Ok(()),
        Err(error)
            if mode == MetadataMode::Copy
                && matches!(
                    error.kind(),
                    io::ErrorKind::PermissionDenied | io::ErrorKind::Unsupported
                ) =>
        {
            Ok(())
        }
        Err(error) => Err(error),
    }
}
