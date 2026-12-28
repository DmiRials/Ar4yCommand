use rustix::fs::{self as rx, AtFlags, Dir, Mode, OFlags, RenameFlags};
use std::{
    collections::{BTreeMap, HashMap},
    ffi::{CStr, OsStr, OsString},
    fs::{self, File, OpenOptions},
    io::{self, Read},
    os::{
        fd::AsFd,
        unix::{
            ffi::OsStrExt,
            fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt, symlink},
        },
    },
    path::{Path, PathBuf},
};

use super::{
    DirectoryIdentity, FileIdentity,
    metadata::{MetadataMode, preserve_metadata},
    trash,
};

pub(crate) fn publish(source: &Path, destination: &Path) -> io::Result<()> {
    rx::renameat_with(
        rx::CWD,
        source,
        rx::CWD,
        destination,
        RenameFlags::NOREPLACE,
    )
    .map_err(Into::into)
}

fn destination_for(source: &Path, directory: &Path) -> io::Result<PathBuf> {
    let name = source.file_name().ok_or(io::ErrorKind::InvalidInput)?;
    Ok(directory.join(name))
}

pub fn move_into(source: &Path, directory: &Path) -> io::Result<()> {
    let destination = destination_for(source, directory)?;
    if source == destination {
        return Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            crate::tr!("Исходная и целевая папки совпадают"),
        ));
    }
    match publish(source, &destination) {
        Err(error) if error.raw_os_error() == Some(rustix::io::Errno::XDEV.raw_os_error()) => {
            Err(io::ErrorKind::CrossesDevices.into())
        }
        result => result,
    }
}

#[cfg(test)]
pub fn move_selected(
    source: &Path,
    identity: FileIdentity,
    directory: &Path,
    destination: DirectoryIdentity,
    control: &mut TransferControl<'_, '_>,
) -> io::Result<()> {
    move_selected_recorded(source, identity, directory, destination, control).map(drop)
}

#[derive(Clone)]
pub(crate) struct MoveRecord {
    pub(crate) source: PathBuf,
    pub(crate) destination: PathBuf,
    pub(crate) source_parent: DirectoryIdentity,
    pub(crate) destination_parent: DirectoryIdentity,
    pub(crate) destination_identity: FileIdentity,
}

pub(crate) fn move_selected_recorded(
    source: &Path,
    identity: FileIdentity,
    directory: &Path,
    destination: DirectoryIdentity,
    control: &mut TransferControl<'_, '_>,
) -> io::Result<Option<MoveRecord>> {
    identity.verify(source)?;
    destination.verify(directory)?;
    check_cancel(control.cancelled)?;
    let source_parent_path = source.parent().ok_or(io::ErrorKind::InvalidInput)?;
    let source_parent = DirectoryIdentity::from_path(source_parent_path)?;
    let error = match move_into(source, directory) {
        Ok(()) => {
            destination.verify(directory)?;
            source_parent.verify(source_parent_path)?;
            let destination_path = destination_for(source, directory)?;
            let destination_identity = FileIdentity::from_path(&destination_path)?;
            return Ok(Some(MoveRecord {
                source: source.to_owned(),
                destination: destination_path,
                source_parent,
                destination_parent: destination,
                destination_identity,
            }));
        }
        Err(error) => error,
    };
    if error.kind() != io::ErrorKind::CrossesDevices && !rename_unsupported(&error) {
        return Err(error);
    }
    identity.verify(source)?;
    let before = if fs::symlink_metadata(source)?.is_dir() {
        Some(tree_snapshot(source, control.cancelled)?)
    } else {
        None
    };
    let copied = copy_staged(
        (source, identity),
        (directory, destination),
        CopyIntent::Ordinary,
        true,
        control,
        &mut |_| CopyChoice::Skip,
    )?;
    if !copied {
        return Err(io::ErrorKind::AlreadyExists.into());
    }
    let source_kept = |error: io::Error| {
        io::Error::other(crate::trf!(
            "Копия создана. Исходный объект оставлен на месте: {error}",
            error = error
        ))
    };
    // Don't remove the source until the final name has been persisted.
    let synced = (|| -> io::Result<()> {
        destination.verify(directory)?;
        let fd = rx::open(
            directory,
            OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )?;
        destination.verify_fd(&fd)?;
        File::from(fd).sync_all()
    })();
    synced.map_err(source_kept)?;
    identity.verify(source).map_err(source_kept)?;
    if let Some(before) = before {
        let after = tree_snapshot(source, control.cancelled).map_err(source_kept)?;
        if before != after {
            return Err(source_kept(source_changed()));
        }
    }
    check_cancel(control.cancelled).map_err(source_kept)?;
    identity.verify(source).map_err(source_kept)?;
    trash(source).map_err(|error| {
        io::Error::other(crate::trf!(
            "Копия создана. Не удалось отправить исходный объект в корзину: {error}",
            error = error
        ))
    })?;
    // A cross-device move no longer has the single original object at the
    // source path. Its removal and a possible trash destination make reversal
    // destructive and ambiguous, so only same-device renames are undoable.
    Ok(None)
}

fn tree_snapshot(
    root: &Path,
    cancelled: &dyn Fn() -> bool,
) -> io::Result<std::collections::BTreeMap<PathBuf, FileIdentity>> {
    let mut pending = vec![root.to_owned()];
    let mut entries = std::collections::BTreeMap::new();
    while let Some(path) = pending.pop() {
        check_cancel(cancelled)?;
        let metadata = fs::symlink_metadata(&path)?;
        if metadata.is_dir() {
            for child in fs::read_dir(&path)? {
                check_cancel(cancelled)?;
                pending.push(child?.path());
                if pending.len() + entries.len() > 100_000 {
                    return Err(io::Error::other(crate::tr!(
                        "Слишком много объектов для проверки перемещения. Используйте F5."
                    )));
                }
            }
        }
        entries.insert(path, FileIdentity::from_metadata(&metadata));
    }
    Ok(entries)
}

pub type CopyProgress<'a> = dyn FnMut(&OsStr, u64, u64) + 'a;

pub(crate) type StageRecorder<'a> = dyn Fn(&Path) -> io::Result<()> + 'a;

pub(crate) fn staging_dir(
    directory: &Path,
    prefix: &str,
    record_stage: Option<&StageRecorder<'_>>,
) -> io::Result<tempfile::TempDir> {
    let mut builder = tempfile::Builder::new();
    builder.permissions(fs::Permissions::from_mode(0o700));
    if let Some(record) = record_stage {
        let name = format!("{prefix}{}", gtk::glib::uuid_string_random());
        record(&directory.join(&name))?;
        // The name is already random and recorded, and mkdir never overwrites.
        builder.prefix(&name).rand_bytes(0).tempdir_in(directory)
    } else {
        builder.prefix(prefix).tempdir_in(directory)
    }
}

pub(crate) struct TransferControl<'a, 'f> {
    pub progress: &'a mut Option<&'f mut CopyProgress<'f>>,
    pub cancelled: &'a dyn Fn() -> bool,
    pub verify: bool,
    pub record_stage: Option<&'a StageRecorder<'a>>,
}

#[derive(Clone, Copy)]
pub(crate) enum CopyChoice {
    Skip,
    Replace,
    KeepBoth,
    Cancel,
}

pub(crate) struct CopyConflict {
    pub destination: PathBuf,
    pub can_replace: bool,
    pub remember: bool,
}

#[derive(Clone, Copy)]
pub(crate) enum CopyIntent {
    Ordinary,
    // Collecting files from several folders is non-destructive, even if
    // another job already set a queue-wide conflict policy.
    Shelf,
    // None means that the name was absent in the other panel.
    Compared(Option<FileIdentity>),
    // Approval applies only to the exact destination shown in the preview.
    Sync(FileIdentity),
}

#[cfg(test)]
pub(crate) fn copy_with_conflicts(
    source: (&Path, FileIdentity),
    target: (&Path, DirectoryIdentity),
    intent: CopyIntent,
    control: &mut TransferControl<'_, '_>,
    resolve: &mut dyn FnMut(CopyConflict) -> CopyChoice,
) -> io::Result<bool> {
    Ok(!matches!(
        copy_staged_path(source, target, intent, false, control, resolve)?,
        CopyDone::Skipped
    ))
}

#[derive(Clone)]
pub(crate) struct TreeSnapshot {
    root: PathBuf,
    entries: BTreeMap<PathBuf, FileIdentity>,
}

impl TreeSnapshot {
    fn capture(root: &Path) -> io::Result<Self> {
        let mut entries = BTreeMap::new();
        let mut pending = vec![root.to_owned()];
        while let Some(path) = pending.pop() {
            let metadata = fs::symlink_metadata(&path)?;
            if metadata.is_dir() {
                for child in fs::read_dir(&path)? {
                    pending.push(child?.path());
                    if pending.len() + entries.len() > 100_000 {
                        return Err(io::Error::other(crate::tr!(
                            "Слишком много объектов для безопасной отмены."
                        )));
                    }
                }
            }
            entries.insert(path, FileIdentity::from_metadata(&metadata));
        }
        Ok(Self {
            root: root.to_owned(),
            entries,
        })
    }

    fn unchanged(&self) -> io::Result<bool> {
        match Self::capture(&self.root) {
            Ok(current) => Ok(current.entries == self.entries),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error),
        }
    }

    fn verify(&self) -> io::Result<()> {
        if self.unchanged()? {
            Ok(())
        } else {
            Err(changed_object(&self.root))
        }
    }
}

fn changed_object(path: &Path) -> io::Error {
    io::Error::other(crate::trf!(
        "Объект «{}» изменился или больше недоступен.",
        super::display(path.as_os_str())
    ))
}

#[derive(Clone)]
pub(crate) struct CopyRecord {
    source: PathBuf,
    source_snapshot: TreeSnapshot,
    destination: PathBuf,
    destination_parent: DirectoryIdentity,
    destination_snapshot: TreeSnapshot,
}

impl CopyRecord {
    fn capture(
        source: &Path,
        source_identity: FileIdentity,
        destination: PathBuf,
        destination_parent: DirectoryIdentity,
    ) -> io::Result<Self> {
        destination_parent.verify(destination.parent().ok_or(io::ErrorKind::InvalidInput)?)?;
        source_identity.verify(source)?;
        Ok(Self {
            source: source.to_owned(),
            source_snapshot: TreeSnapshot::capture(source)?,
            destination_parent,
            destination: destination.clone(),
            destination_snapshot: TreeSnapshot::capture(&destination)?,
        })
    }

    pub(crate) fn check_destination(&self) -> io::Result<()> {
        self.destination_parent.verify(
            self.destination
                .parent()
                .ok_or(io::ErrorKind::InvalidInput)?,
        )?;
        self.destination_snapshot.verify()
    }

    pub(crate) fn check_restore(&self) -> io::Result<()> {
        self.destination_parent.verify(
            self.destination
                .parent()
                .ok_or(io::ErrorKind::InvalidInput)?,
        )?;
        self.source_snapshot.verify()?;
        match fs::symlink_metadata(&self.destination) {
            Ok(_) => Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                crate::trf!(
                    "Имя уже занято: {}",
                    super::display(self.destination.as_os_str())
                ),
            )),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
        }
    }

    pub(crate) fn remove_destination(&self) -> io::Result<()> {
        self.check_destination()?;
        let metadata = fs::symlink_metadata(&self.destination)?;
        if metadata.is_dir() {
            fs::remove_dir_all(&self.destination)
        } else {
            fs::remove_file(&self.destination)
        }
    }

    pub(crate) fn restore_destination(&self) -> io::Result<Self> {
        self.check_restore()?;
        let identity = FileIdentity::from_path(&self.source)?;
        let directory = self
            .destination
            .parent()
            .ok_or(io::ErrorKind::InvalidInput)?
            .to_owned();
        let mut progress = None;
        let mut control = TransferControl {
            progress: &mut progress,
            cancelled: &|| false,
            verify: true,
            record_stage: None,
        };
        let outcome = copy_staged_path(
            (&self.source, identity),
            (&directory, self.destination_parent),
            CopyIntent::Ordinary,
            false,
            &mut control,
            &mut |_| CopyChoice::Cancel,
        )?;
        if !matches!(outcome, CopyDone::Created { .. }) {
            return Err(io::Error::other(crate::tr!(
                "Не удалось восстановить удалённую копию."
            )));
        }
        Self::capture(
            &self.source,
            identity,
            self.destination.clone(),
            self.destination_parent,
        )
    }
}

pub(crate) enum CopyOutcome {
    Skipped,
    Replaced,
    Created(Option<CopyRecord>),
}

pub(crate) fn copy_with_conflicts_recorded(
    source: (&Path, FileIdentity),
    target: (&Path, DirectoryIdentity),
    intent: CopyIntent,
    control: &mut TransferControl<'_, '_>,
    resolve: &mut dyn FnMut(CopyConflict) -> CopyChoice,
) -> io::Result<CopyOutcome> {
    let target_identity = target.1;
    match copy_staged_path(source, target, intent, false, control, resolve)? {
        CopyDone::Skipped => Ok(CopyOutcome::Skipped),
        CopyDone::Replaced => Ok(CopyOutcome::Replaced),
        CopyDone::Created { destination } => Ok(CopyOutcome::Created(
            CopyRecord::capture(source.0, source.1, destination, target_identity).ok(),
        )),
    }
}

pub(super) fn copy_staged(
    source: (&Path, FileIdentity),
    (directory, identity): (&Path, DirectoryIdentity),
    intent: CopyIntent,
    moving: bool,
    control: &mut TransferControl<'_, '_>,
    resolve: &mut dyn FnMut(CopyConflict) -> CopyChoice,
) -> io::Result<bool> {
    Ok(!matches!(
        copy_staged_path(
            source,
            (directory, identity),
            intent,
            moving,
            control,
            resolve
        )?,
        CopyDone::Skipped
    ))
}

enum CopyDone {
    Skipped,
    Replaced,
    Created { destination: PathBuf },
}

fn copy_staged_path(
    (source, source_identity): (&Path, FileIdentity),
    (directory, identity): (&Path, DirectoryIdentity),
    intent: CopyIntent,
    moving: bool,
    control: &mut TransferControl<'_, '_>,
    resolve: &mut dyn FnMut(CopyConflict) -> CopyChoice,
) -> io::Result<CopyDone> {
    identity.verify(directory)?;
    let directory = directory.canonicalize()?;
    identity.verify(&directory)?;
    let mut destination = destination_for(source, &directory)?;
    let mut staging = None;
    let mut copy_number = 1;
    let mut keep_both = false;
    loop {
        check_cancel(control.cancelled)?;
        identity.verify(&directory)?;
        let destination_meta = match fs::symlink_metadata(&destination) {
            Ok(meta) => Some(meta),
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => return Err(error),
        };
        if let CopyIntent::Sync(expected) = intent {
            if destination_meta.as_ref().map(FileIdentity::from_metadata) != Some(expected) {
                return Err(io::Error::other(crate::tr!(
                    "Назначение изменилось. Повторите синхронизацию."
                )));
            }
        }
        if let CopyIntent::Compared(expected) = intent {
            if !keep_both && destination_meta.as_ref().map(FileIdentity::from_metadata) != expected
            {
                return Err(io::Error::other(crate::tr!(
                    "Назначение изменилось. Сравните папки заново."
                )));
            }
        }
        let mut replacement = None;
        if let Some(meta) = destination_meta {
            if !keep_both {
                let source_meta = fs::symlink_metadata(source)?;
                let can_replace = !matches!(intent, CopyIntent::Shelf)
                    && source_meta.is_file()
                    && meta.is_file()
                    && (source_meta.dev(), source_meta.ino()) != (meta.dev(), meta.ino());
                let choice = if matches!(intent, CopyIntent::Sync(_)) {
                    CopyChoice::Replace
                } else {
                    resolve(CopyConflict {
                        destination: destination.clone(),
                        can_replace,
                        remember: matches!(intent, CopyIntent::Ordinary),
                    })
                };
                match choice {
                    CopyChoice::Skip => return Ok(CopyDone::Skipped),
                    CopyChoice::KeepBoth => keep_both = true,
                    CopyChoice::Replace if can_replace => {
                        replacement = Some(FileIdentity::from_metadata(&meta))
                    }
                    CopyChoice::Replace => {
                        return Err(io::Error::other(crate::tr!(
                            "Заменять можно только разные обычные файлы."
                        )));
                    }
                    CopyChoice::Cancel => return Err(io::ErrorKind::Interrupted.into()),
                }
            }
            if keep_both {
                destination = copy_name(source, &directory, copy_number)?;
                copy_number += 1;
                continue;
            }
        }
        let staged = match &staging {
            Some(staging) => staging,
            None => {
                source_identity.verify(source)?;
                staging.insert(stage_copy(source, &directory, moving, control)?)
            }
        }
        .path()
        .join("item");
        check_cancel(control.cancelled)?;
        identity.verify(&directory)?;
        source_identity.verify(source)?;
        if let Some(replacement) = replacement {
            if !fs::symlink_metadata(&staged)?.is_file() {
                return Err(io::Error::other(crate::tr!("Исходный файл изменился.")));
            }
            replacement.verify(&destination)?;
            fs::rename(staged, destination)?;
            return Ok(CopyDone::Replaced);
        }
        match publish_copy(&staged, &destination, publish) {
            Ok(()) => return Ok(CopyDone::Created { destination }),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
    }
}

pub(crate) fn copy_name(source: &Path, directory: &Path, number: usize) -> io::Result<PathBuf> {
    let stem = source.file_stem().ok_or(io::ErrorKind::InvalidInput)?;
    let suffix = crate::trf!(" (копия {number})", number = number);
    let limit = rx::statvfs(directory)?.f_namemax as usize;
    let stem_limit = limit
        .checked_sub(suffix.len())
        .ok_or(io::ErrorKind::InvalidInput)?;
    let extension = source
        .extension()
        .filter(|extension| extension.len() < stem_limit);
    let stem_limit = stem_limit - extension.map_or(0, |extension| extension.len() + 1);
    let mut end = stem.len().min(stem_limit);
    if let Some(text) = stem.to_str() {
        while !text.is_char_boundary(end) {
            end -= 1;
        }
    }
    let mut name = OsString::from(OsStr::from_bytes(&stem.as_bytes()[..end]));
    name.push(suffix);
    if let Some(extension) = extension {
        name.push(".");
        name.push(extension);
    }
    Ok(directory.join(name))
}

fn stage_copy(
    source: &Path,
    directory: &Path,
    moving: bool,
    control: &mut TransferControl<'_, '_>,
) -> io::Result<tempfile::TempDir> {
    let source_parent = rx::open(
        source.parent().ok_or(io::ErrorKind::InvalidInput)?,
        OFlags::PATH | OFlags::DIRECTORY,
        Mode::empty(),
    )?;
    let name = source.file_name().ok_or(io::ErrorKind::InvalidInput)?;
    let source_stat = rx::statat(&source_parent, name, AtFlags::SYMLINK_NOFOLLOW)?;
    if rx::FileType::from_raw_mode(source_stat.st_mode) == rx::FileType::Directory {
        for ancestor in directory.ancestors() {
            let stat = rx::stat(ancestor)?;
            if (stat.st_dev, stat.st_ino) == (source_stat.st_dev, source_stat.st_ino) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    crate::tr!("Нельзя скопировать папку внутрь неё самой"),
                ));
            }
        }
    }

    // Keep incomplete trees hidden, and only expose a completed copy via atomic rename.
    let staging = staging_dir(directory, ".ar4y-copy-", control.record_stage)?;
    let staged = staging.path().join("item");
    let stat = rx::stat(staging.path())?;
    let mut tree = CopyTree {
        ancestors: vec![(stat.st_dev, stat.st_ino)],
        hard_links: HashMap::new(),
        moving,
    };
    copy_entry(&source_parent, name, &staged, &mut tree, control)?;
    if moving {
        File::open(staging.path())?.sync_all()?;
    }
    Ok(staging)
}

fn check_cancel(cancelled: &dyn Fn() -> bool) -> io::Result<()> {
    if cancelled() {
        Err(io::Error::new(
            io::ErrorKind::Interrupted,
            crate::tr!("Операция отменена."),
        ))
    } else {
        Ok(())
    }
}

pub(crate) fn publish_copy(
    staged: &Path,
    destination: &Path,
    rename: impl FnOnce(&Path, &Path) -> io::Result<()>,
) -> io::Result<()> {
    let result = rename(staged, destination);
    if result.as_ref().is_err_and(rename_unsupported) && fs::symlink_metadata(staged)?.is_file() {
        // A hard link publishes the complete regular file without replacing an existing entry.
        return fs::hard_link(staged, destination);
    }
    result
}

fn rename_unsupported(error: &io::Error) -> bool {
    matches!(
        error
            .raw_os_error()
            .map(rustix::io::Errno::from_raw_os_error),
        Some(rustix::io::Errno::INVAL | rustix::io::Errno::NOSYS | rustix::io::Errno::OPNOTSUPP)
    )
}

struct CopyTree {
    ancestors: Vec<(u64, u64)>,
    hard_links: HashMap<(u64, u64), (PathBuf, rx::Stat)>,
    moving: bool,
}

fn same_source(left: &rx::Stat, right: &rx::Stat) -> bool {
    left.st_dev == right.st_dev
        && left.st_ino == right.st_ino
        && left.st_mode == right.st_mode
        && left.st_size == right.st_size
        && (left.st_mtime, left.st_mtime_nsec) == (right.st_mtime, right.st_mtime_nsec)
        && (left.st_ctime, left.st_ctime_nsec) == (right.st_ctime, right.st_ctime_nsec)
}

pub(super) fn source_changed() -> io::Error {
    io::Error::other(crate::tr!(
        "Исходный объект изменился во время копирования."
    ))
}

pub(crate) fn verify_copied_file(
    mut input: &File,
    before: &fs::Metadata,
    copied: u64,
) -> io::Result<()> {
    // Reaching st_size doesn't imply EOF (e.g. procfs can report zero for a
    // readable file). Never publish the prefix as though it were the whole file.
    match input.read_exact(&mut [0]) {
        Ok(()) => {
            return Err(io::Error::other(crate::tr!(
                "Размер исходного файла не соответствует его содержимому."
            )));
        }
        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => {}
        Err(error) => return Err(error),
    }
    let after = input.metadata()?;
    if copied != before.len()
        || after.len() != before.len()
        || FileIdentity::from_metadata(before) != FileIdentity::from_metadata(&after)
        || (before.mtime(), before.mtime_nsec()) != (after.mtime(), after.mtime_nsec())
    {
        return Err(source_changed());
    }
    Ok(())
}

pub(super) fn verify_bytes(
    input: &File,
    output: &File,
    size: u64,
    cancelled: &dyn Fn() -> bool,
) -> io::Result<()> {
    use std::os::unix::fs::FileExt;
    let mut left = vec![0; size.min(256 * 1024) as usize];
    let mut right = vec![0; left.len()];
    let mut offset = 0;
    while offset < size {
        check_cancel(cancelled)?;
        let n = (size - offset).min(left.len() as u64) as usize;
        input.read_exact_at(&mut left[..n], offset)?;
        output.read_exact_at(&mut right[..n], offset)?;
        if left[..n] != right[..n] {
            return Err(io::Error::other(crate::tr!(
                "Содержимое копии отличается от оригинала."
            )));
        }
        offset += n as u64;
    }
    if output.metadata()?.len() != size {
        return Err(io::Error::other(crate::tr!(
            "Размер копии отличается от оригинала."
        )));
    }
    Ok(())
}

fn copy_entry(
    parent: impl AsFd,
    name: &OsStr,
    destination: &Path,
    tree: &mut CopyTree,
    control: &mut TransferControl<'_, '_>,
) -> io::Result<()> {
    let parent = parent.as_fd();
    check_cancel(control.cancelled)?;
    let stat = rx::statat(parent, name, AtFlags::SYMLINK_NOFOLLOW)?;
    let id = (stat.st_dev, stat.st_ino);
    let ty = rx::FileType::from_raw_mode(stat.st_mode);
    let remember_link =
        stat.st_nlink > 1 && matches!(ty, rx::FileType::RegularFile | rx::FileType::Symlink);
    if remember_link {
        if let Some((first, before)) = tree.hard_links.get(&id) {
            if !same_source(before, &stat) {
                return Err(source_changed());
            }
            // Deliberately don't dereference a hard-linked symbolic link.
            rx::linkat(rx::CWD, first, rx::CWD, destination, AtFlags::empty())?;
            if !same_source(&stat, &rx::statat(parent, name, AtFlags::SYMLINK_NOFOLLOW)?) {
                return Err(source_changed());
            }
            return Ok(());
        }
    }
    match ty {
        rx::FileType::Directory => {
            let input = File::from(rx::openat(
                parent,
                name,
                OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::empty(),
            )?);
            if !same_source(&stat, &rx::fstat(&input)?) {
                return Err(source_changed());
            }
            let metadata = input.metadata()?;
            if tree.ancestors.len() > 256 || tree.ancestors.contains(&id) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    crate::tr!("Цикл или слишком глубокое дерево каталогов"),
                ));
            }
            // Populate with private permissions, then restore metadata for F6.
            fs::DirBuilder::new().mode(0o700).create(destination)?;
            tree.ancestors.push(id);
            for item in Dir::read_from(&input)? {
                check_cancel(control.cancelled)?;
                let item = item?;
                let name: &CStr = item.file_name();
                if matches!(name.to_bytes(), b"." | b"..") {
                    continue;
                }
                let name = OsStr::from_bytes(name.to_bytes());
                copy_entry(&input, name, &destination.join(name), tree, control)?;
            }
            tree.ancestors.pop();
            let output = File::from(rx::open(
                destination,
                OFlags::RDONLY | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::empty(),
            )?);
            preserve_metadata(&input, &output, &metadata, metadata_mode(tree.moving))?;
            if tree.moving {
                output.sync_all()?;
            }
        }
        rx::FileType::Symlink => {
            let target = rx::readlinkat(parent, name, Vec::new())?;
            symlink(OsStr::from_bytes(target.as_bytes()), destination)?;
            preserve_symlink_metadata(destination, &stat, tree.moving)?;
        }
        rx::FileType::RegularFile => {
            let fd = rx::openat(
                parent,
                name,
                OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC,
                Mode::empty(),
            )?;
            if !same_source(&stat, &rx::fstat(&fd)?) {
                return Err(source_changed());
            }
            let mut input = File::from(fd);
            let metadata = input.metadata()?;
            // Both copies and cross-device moves populate a private staging file
            // and restore the final permissions, ACLs and ownership afterwards.
            let mut output = OpenOptions::new()
                .read(control.verify)
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(destination)?;
            let total = metadata.len();
            let mut copied = 0;
            if let Some(update) = control.progress.as_mut() {
                update(name, copied, total);
            }
            while copied < total {
                check_cancel(control.cancelled)?;
                let chunk = io::copy(
                    &mut (&mut input).take((total - copied).min(4 * 1024 * 1024)),
                    &mut output,
                )?;
                if chunk == 0 {
                    return Err(source_changed());
                }
                copied += chunk;
                if let Some(update) = control.progress.as_mut() {
                    update(name, copied, total);
                }
            }
            check_cancel(control.cancelled)?;
            verify_copied_file(&input, &metadata, copied)?;
            if control.verify {
                output.sync_all()?;
                verify_bytes(&input, &output, copied, control.cancelled)?;
                verify_copied_file(&input, &metadata, copied)?;
            }
            preserve_metadata(&input, &output, &metadata, metadata_mode(tree.moving))?;
            // Surface delayed write/space errors before replacing anything.
            output.sync_all()?;
        }
        _ => {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                crate::tr!("Специальные файлы не копируются"),
            ));
        }
    }
    if !same_source(&stat, &rx::statat(parent, name, AtFlags::SYMLINK_NOFOLLOW)?) {
        return Err(source_changed());
    }
    if remember_link {
        tree.hard_links.insert(id, (destination.to_owned(), stat));
    }
    Ok(())
}

fn metadata_mode(moving: bool) -> MetadataMode {
    if moving {
        MetadataMode::CrossDeviceMove
    } else {
        MetadataMode::Copy
    }
}

fn preserve_symlink_metadata(destination: &Path, stat: &rx::Stat, moving: bool) -> io::Result<()> {
    let output = fs::symlink_metadata(destination)?;
    if output.uid() != stat.st_uid || output.gid() != stat.st_gid {
        match rx::chownat(
            rx::CWD,
            destination,
            Some(rx::Uid::from_raw(stat.st_uid)),
            Some(rx::Gid::from_raw(stat.st_gid)),
            AtFlags::SYMLINK_NOFOLLOW,
        ) {
            Ok(()) => {}
            Err(rustix::io::Errno::PERM | rustix::io::Errno::ACCESS) if !moving => {}
            Err(error) => return Err(error.into()),
        }
    }
    match rx::utimensat(
        rx::CWD,
        destination,
        &rx::Timestamps {
            last_access: rx::Timespec {
                tv_sec: stat.st_atime,
                tv_nsec: stat.st_atime_nsec as i64,
            },
            last_modification: rx::Timespec {
                tv_sec: stat.st_mtime,
                tv_nsec: stat.st_mtime_nsec as i64,
            },
        },
        AtFlags::SYMLINK_NOFOLLOW,
    ) {
        Ok(()) => Ok(()),
        Err(rustix::io::Errno::PERM | rustix::io::Errno::ACCESS) if !moving => Ok(()),
        Err(error) => Err(error.into()),
    }
}
