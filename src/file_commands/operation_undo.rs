#[derive(Clone)]
pub(crate) struct MoveStep {
    from: std::path::PathBuf,
    to: std::path::PathBuf,
    from_parent: crate::files::DirectoryIdentity,
    to_parent: crate::files::DirectoryIdentity,
    expected: crate::files::FileIdentity,
}

impl MoveStep {
    fn from_record(record: crate::files::MoveRecord) -> Self {
        Self {
            from: record.destination,
            to: record.source,
            from_parent: record.destination_parent,
            to_parent: record.source_parent,
            expected: record.destination_identity,
        }
    }

    fn from_reverse(from: &std::path::Path, to: &std::path::Path) -> std::io::Result<Self> {
        let from_parent_path = from.parent().ok_or(std::io::ErrorKind::InvalidInput)?;
        let to_parent_path = to.parent().ok_or(std::io::ErrorKind::InvalidInput)?;
        Ok(Self {
            from: from.to_owned(),
            to: to.to_owned(),
            from_parent: crate::files::DirectoryIdentity::from_path(from_parent_path)?,
            to_parent: crate::files::DirectoryIdentity::from_path(to_parent_path)?,
            expected: crate::files::FileIdentity::from_path(from)?,
        })
    }

    fn open_parent(
        &self,
        path: &std::path::Path,
        identity: crate::files::DirectoryIdentity,
    ) -> std::io::Result<std::os::fd::OwnedFd> {
        use rustix::fs::{Mode, OFlags};
        let fd = rustix::fs::open(
            path,
            OFlags::PATH | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )?;
        identity.verify_fd(&fd)?;
        Ok(fd)
    }

    fn open_parents(&self) -> std::io::Result<(std::os::fd::OwnedFd, std::os::fd::OwnedFd)> {
        let from = self.from.parent().ok_or(std::io::ErrorKind::InvalidInput)?;
        let to = self.to.parent().ok_or(std::io::ErrorKind::InvalidInput)?;
        Ok((
            self.open_parent(from, self.from_parent)?,
            self.open_parent(to, self.to_parent)?,
        ))
    }

    fn changed_error(&self) -> std::io::Error {
        std::io::Error::other(crate::trf!(
            "Объект «{}» изменился или больше недоступен.",
            crate::files::display(self.from.as_os_str())
        ))
    }

    fn occupied_error(&self) -> std::io::Error {
        std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            crate::trf!(
                "Имя уже занято: {}",
                crate::files::display(self.to.as_os_str())
            ),
        )
    }

    fn check_open(
        &self,
        from: &std::os::fd::OwnedFd,
        to: &std::os::fd::OwnedFd,
    ) -> std::io::Result<()> {
        let from_name = self
            .from
            .file_name()
            .ok_or(std::io::ErrorKind::InvalidInput)?;
        let to_name = self
            .to
            .file_name()
            .ok_or(std::io::ErrorKind::InvalidInput)?;
        match crate::files::FileIdentity::at(from, from_name) {
            Ok(actual) if actual == self.expected => {}
            Ok(_) => return Err(self.changed_error()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Err(self.changed_error());
            }
            Err(error) => return Err(error),
        }
        match crate::files::FileIdentity::at(to, to_name) {
            Ok(_) => Err(self.occupied_error()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
        }
    }

    fn check(&self) -> std::io::Result<()> {
        let (from, to) = self.open_parents()?;
        self.check_open(&from, &to)
    }

    fn run(&mut self) -> std::io::Result<()> {
        use rustix::fs::{Mode, OFlags, RenameFlags};
        let (from_dir, to_dir) = self.open_parents()?;
        self.check_open(&from_dir, &to_dir)?;
        let from_name = self
            .from
            .file_name()
            .ok_or(std::io::ErrorKind::InvalidInput)?;
        let to_name = self
            .to
            .file_name()
            .ok_or(std::io::ErrorKind::InvalidInput)?;
        let object = std::fs::File::from(
            rustix::fs::openat(
                &from_dir,
                from_name,
                OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC,
                Mode::empty(),
            )
            .map_err(|error| {
                if error == rustix::io::Errno::NOENT {
                    self.changed_error()
                } else {
                    error.into()
                }
            })?,
        );
        if crate::files::FileIdentity::from_metadata(&object.metadata()?) != self.expected {
            return Err(self.changed_error());
        }
        rustix::fs::renameat_with(
            &from_dir,
            from_name,
            &to_dir,
            to_name,
            RenameFlags::NOREPLACE,
        )
        .map_err(|error| {
            if error == rustix::io::Errno::EXIST {
                self.occupied_error()
            } else {
                std::io::Error::from(error)
            }
        })?;
        let after = crate::files::FileIdentity::from_metadata(&object.metadata()?);
        if !crate::files::FileIdentity::at(&to_dir, to_name).is_ok_and(|actual| actual == after) {
            return Err(std::io::Error::other(crate::trf!(
                "Не удалось подтвердить новое имя «{}». Отмена для этого объекта недоступна.",
                crate::files::display(self.to.as_os_str())
            )));
        }
        std::mem::swap(&mut self.from, &mut self.to);
        std::mem::swap(&mut self.from_parent, &mut self.to_parent);
        self.expected = after;
        Ok(())
    }
}

#[derive(Clone)]
pub(crate) enum UndoAction {
    Move(MoveStep),
    Copy {
        record: crate::files::CopyRecord,
        present: bool,
    },
    Directory {
        record: crate::files::DirectoryRecord,
        present: bool,
    },
}

impl UndoAction {
    pub(crate) fn copy(record: crate::files::CopyRecord) -> Self {
        Self::Copy {
            record,
            present: true,
        }
    }

    pub(crate) fn move_record(record: crate::files::MoveRecord) -> Self {
        Self::Move(MoveStep::from_record(record))
    }

    pub(crate) fn directory(record: crate::files::DirectoryRecord) -> Self {
        Self::Directory {
            record,
            present: true,
        }
    }

    fn check_undo(&self) -> std::io::Result<()> {
        match self {
            Self::Move(step) => step.check(),
            Self::Copy {
                record,
                present: true,
            } => record.check_destination(),
            Self::Copy { present: false, .. } => Ok(()),
            Self::Directory {
                record,
                present: true,
            } => record.check_removal(),
            Self::Directory { present: false, .. } => Ok(()),
        }
    }

    fn check_redo(&self) -> std::io::Result<()> {
        match self {
            Self::Move(step) => step.check(),
            Self::Copy {
                record,
                present: false,
            } => record.check_restore(),
            Self::Copy { present: true, .. } => Ok(()),
            Self::Directory {
                record,
                present: false,
            } => record.check_recreation(),
            Self::Directory { present: true, .. } => Ok(()),
        }
    }

    fn undo(&mut self) -> std::io::Result<()> {
        match self {
            Self::Move(step) => step.run(),
            Self::Copy { record, present } if *present => {
                record.remove_destination()?;
                *present = false;
                Ok(())
            }
            Self::Copy { .. } => Ok(()),
            Self::Directory { record, present } if *present => {
                record.remove()?;
                *present = false;
                Ok(())
            }
            Self::Directory { .. } => Ok(()),
        }
    }

    fn redo(&mut self) -> std::io::Result<()> {
        match self {
            Self::Move(step) => step.run(),
            Self::Copy { record, present } if !*present => {
                *record = record.restore_destination()?;
                *present = true;
                Ok(())
            }
            Self::Copy { .. } => Ok(()),
            Self::Directory { record, present } if !*present => {
                *record = record.recreate()?;
                *present = true;
                Ok(())
            }
            Self::Directory { .. } => Ok(()),
        }
    }
}

#[derive(Clone)]
enum EntryBody {
    Actions(Vec<UndoAction>),
    Rename(Option<super::RenameUndo>),
}

#[derive(Clone)]
pub(crate) struct HistoryEntry {
    description: String,
    body: EntryBody,
}

impl HistoryEntry {
    pub(crate) fn new(description: impl Into<String>, actions: Vec<UndoAction>) -> Self {
        Self {
            description: description.into(),
            body: EntryBody::Actions(actions),
        }
    }

    pub(crate) fn rename(description: impl Into<String>, undo: super::RenameUndo) -> Self {
        Self {
            description: description.into(),
            body: EntryBody::Rename((!undo.is_empty()).then_some(undo)),
        }
    }

    pub(crate) fn description(&self) -> &str {
        &self.description
    }

    pub(crate) fn len(&self) -> usize {
        match &self.body {
            EntryBody::Actions(actions) => actions.len(),
            EntryBody::Rename(undo) => undo.as_ref().map_or(0, super::RenameUndo::len),
        }
    }

    pub(crate) fn can_redo(&self) -> bool {
        match &self.body {
            EntryBody::Actions(actions) => !actions.is_empty(),
            EntryBody::Rename(_) => false,
        }
    }

    fn is_empty(&self) -> bool {
        match &self.body {
            EntryBody::Actions(actions) => actions.is_empty(),
            EntryBody::Rename(undo) => undo.is_none(),
        }
    }

    pub(crate) fn undo(&mut self) -> std::io::Result<usize> {
        match &mut self.body {
            EntryBody::Actions(actions) => {
                for action in actions.iter().rev() {
                    action.check_undo()?;
                }
                let count = actions.len();
                for action in actions.iter_mut().rev() {
                    action.undo()?;
                }
                Ok(count)
            }
            EntryBody::Rename(undo) => {
                let undo = undo.as_mut().ok_or_else(|| {
                    std::io::Error::other(crate::tr!("Нет локального переименования для отмены."))
                })?;
                let redo_paths = undo
                    .paths()
                    .map(|(current, previous)| (previous.to_owned(), current.to_owned()))
                    .collect::<Vec<_>>();
                let count = undo.revert()?;
                let moves = redo_paths
                    .into_iter()
                    .filter_map(|(from, to)| {
                        let step = MoveStep::from_reverse(&from, &to).ok()?;
                        step.check().ok()?;
                        Some(UndoAction::Move(step))
                    })
                    .collect();
                self.body = EntryBody::Actions(moves);
                Ok(count)
            }
        }
    }

    pub(crate) fn redo(&mut self) -> std::io::Result<usize> {
        let EntryBody::Actions(actions) = &mut self.body else {
            return Err(std::io::Error::other(crate::tr!(
                "Повтор для переименования недоступен."
            )));
        };
        for action in actions.iter() {
            action.check_redo()?;
        }
        let count = actions.len();
        for action in actions.iter_mut() {
            action.redo()?;
        }
        Ok(count)
    }
}

const HISTORY_LIMIT: usize = 20;

#[derive(Default)]
pub(crate) struct OperationHistory {
    entries: std::collections::VecDeque<HistoryEntry>,
    redo: std::collections::VecDeque<HistoryEntry>,
}

impl OperationHistory {
    pub(crate) fn record(&mut self, entry: HistoryEntry) {
        if entry.is_empty() {
            return;
        }
        self.entries.push_back(entry);
        while self.entries.len() > HISTORY_LIMIT {
            self.entries.pop_front();
        }
        self.redo.clear();
    }

    pub(crate) fn can_undo(&self) -> bool {
        !self.entries.is_empty()
    }

    pub(crate) fn can_redo(&self) -> bool {
        !self.redo.is_empty()
    }

    #[cfg(test)]
    pub(crate) fn undo_len(&self) -> usize {
        self.entries.len()
    }

    pub(crate) fn peek_undo(&self) -> Option<&HistoryEntry> {
        self.entries.back()
    }

    pub(crate) fn peek_redo(&self) -> Option<&HistoryEntry> {
        self.redo.back()
    }

    pub(crate) fn take_undo(&mut self) -> Option<HistoryEntry> {
        self.entries.pop_back()
    }

    pub(crate) fn take_redo(&mut self) -> Option<HistoryEntry> {
        self.redo.pop_back()
    }

    pub(crate) fn finish_undo(
        &mut self,
        entry: HistoryEntry,
        result: std::io::Result<usize>,
    ) -> std::io::Result<usize> {
        match result {
            Ok(count) => {
                if entry.can_redo() {
                    self.redo.push_back(entry);
                }
                Ok(count)
            }
            Err(error) => {
                self.entries.push_back(entry);
                Err(error)
            }
        }
    }

    pub(crate) fn finish_redo(
        &mut self,
        entry: HistoryEntry,
        result: std::io::Result<usize>,
    ) -> std::io::Result<usize> {
        match result {
            Ok(count) => {
                self.entries.push_back(entry);
                while self.entries.len() > HISTORY_LIMIT {
                    self.entries.pop_front();
                }
                Ok(count)
            }
            Err(error) => {
                self.redo.push_back(entry);
                Err(error)
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn undo(&mut self) -> std::io::Result<usize> {
        let mut entry = self
            .entries
            .pop_back()
            .ok_or_else(|| std::io::Error::other(crate::tr!("Нет операции для отмены.")))?;
        let result = entry.undo();
        self.finish_undo(entry, result)
    }

    #[cfg(test)]
    pub(crate) fn redo(&mut self) -> std::io::Result<usize> {
        let mut entry = self
            .redo
            .pop_back()
            .ok_or_else(|| std::io::Error::other(crate::tr!("Нет операции для повтора.")))?;
        let result = entry.redo();
        self.finish_redo(entry, result)
    }
}

#[cfg(test)]
mod tests {
    use crate::{
        file_commands::{HistoryEntry, OperationHistory, UndoAction},
        files::{
            self, CopyChoice, CopyIntent, CopyOutcome, DirectoryIdentity, FileIdentity,
            TransferControl,
        },
    };
    use std::{fs, io, os::unix::fs::symlink, path::Path};

    fn copy_record(source: &Path, target: &Path) -> io::Result<files::CopyRecord> {
        let directory = DirectoryIdentity::from_path(target)?;
        let identity = FileIdentity::from_path(source)?;
        let mut progress = None;
        let mut control = TransferControl {
            progress: &mut progress,
            cancelled: &|| false,
            verify: true,
            record_stage: None,
        };
        match files::copy_with_conflicts_recorded(
            (source, identity),
            (target, directory),
            CopyIntent::Ordinary,
            &mut control,
            &mut |_| CopyChoice::KeepBoth,
        )? {
            CopyOutcome::Created(Some(record)) => Ok(record),
            _ => Err(io::Error::other("copy record was not created")),
        }
    }

    #[test]
    fn undo_and_redo_a_new_copy_without_touching_the_source() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        let source = root.path().join("source");
        let target = root.path().join("target");
        fs::create_dir_all(source.join("nested"))?;
        fs::create_dir(&target)?;
        fs::write(source.join("nested").join("report.txt"), b"original")?;

        let record = copy_record(&source, &target)?;
        let copied = target.join("source");
        let mut history = OperationHistory::default();
        history.record(HistoryEntry::new(
            "Копирование",
            vec![UndoAction::copy(record)],
        ));

        assert_eq!(history.undo()?, 1);
        assert!(!copied.exists());
        assert_eq!(
            fs::read(source.join("nested").join("report.txt"))?,
            b"original"
        );
        assert!(history.can_redo());

        assert_eq!(history.redo()?, 1);
        assert_eq!(
            fs::read(copied.join("nested").join("report.txt"))?,
            b"original"
        );
        assert!(history.can_undo());
        assert_eq!(history.undo()?, 1);
        assert!(!copied.exists());
        Ok(())
    }

    #[test]
    fn undo_refuses_a_changed_copy_or_symlink_substitution() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        let source = root.path().join("source");
        let target = root.path().join("target");
        fs::create_dir(&target)?;
        fs::write(&source, b"original")?;
        let record = copy_record(&source, &target)?;
        let copied = target.join("source");
        fs::write(&copied, b"changed")?;
        let mut history = OperationHistory::default();
        history.record(HistoryEntry::new(
            "Копирование",
            vec![UndoAction::copy(record)],
        ));

        assert!(history.undo().is_err());
        assert_eq!(fs::read(&copied)?, b"changed");
        assert!(history.can_undo());

        let other = root.path().join("other");
        fs::write(&other, b"other")?;
        fs::remove_file(&copied)?;
        symlink(&other, &copied)?;
        assert!(history.undo().is_err());
        assert!(fs::symlink_metadata(&copied)?.file_type().is_symlink());
        Ok(())
    }

    #[test]
    fn replacing_an_existing_file_does_not_create_an_undo_record() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        let source = root.path().join("source");
        let target = root.path().join("target");
        fs::create_dir(&target)?;
        fs::write(&source, b"new")?;
        fs::write(target.join("source"), b"old")?;
        let directory = DirectoryIdentity::from_path(&target)?;
        let identity = FileIdentity::from_path(&source)?;
        let mut progress = None;
        let mut control = TransferControl {
            progress: &mut progress,
            cancelled: &|| false,
            verify: false,
            record_stage: None,
        };

        let outcome = files::copy_with_conflicts_recorded(
            (&source, identity),
            (&target, directory),
            CopyIntent::Ordinary,
            &mut control,
            &mut |_| CopyChoice::Replace,
        )?;
        assert!(matches!(outcome, CopyOutcome::Replaced));
        assert_eq!(fs::read(target.join("source"))?, b"new");
        Ok(())
    }

    #[test]
    fn undo_and_redo_a_local_move_and_reject_a_replacement() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        let left = root.path().join("left");
        let right = root.path().join("right");
        fs::create_dir(&left)?;
        fs::create_dir(&right)?;
        let source = left.join("name-\u{00ff}.txt");
        let destination = right.join("name-\u{00ff}.txt");
        fs::write(&source, b"moved")?;
        let identity = FileIdentity::from_path(&source)?;
        let directory = DirectoryIdentity::from_path(&right)?;
        let mut progress = None;
        let mut control = TransferControl {
            progress: &mut progress,
            cancelled: &|| false,
            verify: false,
            record_stage: None,
        };
        let record =
            files::move_selected_recorded(&source, identity, &right, directory, &mut control)?
                .expect("same-device move must be undoable");
        let mut history = OperationHistory::default();
        history.record(HistoryEntry::new(
            "Перемещение",
            vec![UndoAction::move_record(record)],
        ));

        assert_eq!(history.undo()?, 1);
        assert_eq!(fs::read(&source)?, b"moved");
        assert!(!destination.exists());
        assert_eq!(history.redo()?, 1);
        assert_eq!(fs::read(&destination)?, b"moved");
        assert!(!source.exists());

        fs::remove_file(&destination)?;
        fs::write(&destination, b"replacement")?;
        assert!(history.undo().is_err());
        assert_eq!(fs::read(&destination)?, b"replacement");
        assert!(!source.exists());
        Ok(())
    }

    #[test]
    fn undo_refuses_a_move_when_a_parent_was_replaced_by_a_symlink() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        let left = root.path().join("left");
        let right = root.path().join("right");
        let parked = root.path().join("parked");
        fs::create_dir(&left)?;
        fs::create_dir(&right)?;
        let source = left.join("file");
        fs::write(&source, b"moved")?;
        let identity = FileIdentity::from_path(&source)?;
        let directory = DirectoryIdentity::from_path(&right)?;
        let mut progress = None;
        let mut control = TransferControl {
            progress: &mut progress,
            cancelled: &|| false,
            verify: false,
            record_stage: None,
        };
        let record =
            files::move_selected_recorded(&source, identity, &right, directory, &mut control)?
                .unwrap();
        let mut history = OperationHistory::default();
        history.record(HistoryEntry::new(
            "Перемещение",
            vec![UndoAction::move_record(record)],
        ));
        fs::rename(&right, &parked)?;
        symlink(&parked, &right)?;
        assert!(history.undo().is_err());
        assert_eq!(fs::read(parked.join("file"))?, b"moved");
        assert!(!source.exists());
        Ok(())
    }

    #[test]
    fn undo_and_redo_an_empty_folder_and_refuse_to_remove_its_contents() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        let record = files::make_dir_recorded(root.path(), "new folder")?;
        let created = root.path().join("new folder");
        let mut history = OperationHistory::default();
        history.record(HistoryEntry::new(
            "Создание папки",
            vec![UndoAction::directory(record)],
        ));

        assert_eq!(history.undo()?, 1);
        assert!(!created.exists());
        assert_eq!(history.redo()?, 1);
        assert!(created.is_dir());
        assert_eq!(history.undo()?, 1);
        assert_eq!(history.redo()?, 1);
        fs::write(created.join("keep.txt"), b"content")?;
        assert!(history.undo().is_err());
        assert_eq!(fs::read(created.join("keep.txt"))?, b"content");
        Ok(())
    }

    #[test]
    fn history_keeps_twenty_operations_and_clears_redo_after_a_new_action() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        let mut history = OperationHistory::default();
        for number in 0..25 {
            let name = format!("folder-{number}");
            let record = files::make_dir_recorded(root.path(), &name)?;
            history.record(HistoryEntry::new(
                format!("Создание папки {name}"),
                vec![UndoAction::directory(record)],
            ));
        }
        assert_eq!(history.undo_len(), 20);
        assert_eq!(history.undo()?, 1);
        assert!(history.can_redo());
        let record = files::make_dir_recorded(root.path(), "new")?;
        history.record(HistoryEntry::new(
            "Новая операция",
            vec![UndoAction::directory(record)],
        ));
        assert!(!history.can_redo());
        assert_eq!(history.undo_len(), 20);
        Ok(())
    }

    #[test]
    fn rename_can_be_undone_and_redone_through_the_shared_history() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        let source = root.path().join("old name.txt");
        let renamed = root.path().join("new name.txt");
        fs::write(&source, b"content")?;
        let selected = (
            source.clone(),
            crate::files::FileIdentity::from_path(&source)?,
        );
        let report = crate::file_commands::rename(&selected, "new name.txt")?;
        let mut history = OperationHistory::default();
        history.record(HistoryEntry::rename("Переименование", report.undo));

        assert_eq!(history.undo()?, 1);
        assert_eq!(fs::read(&source)?, b"content");
        assert!(!renamed.exists());
        assert!(history.can_redo());
        assert_eq!(history.redo()?, 1);
        assert_eq!(fs::read(&renamed)?, b"content");
        assert!(!source.exists());
        Ok(())
    }

    #[test]
    fn history_entry_reports_its_description_and_action_count() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        let record = files::make_dir_recorded(root.path(), "described")?;
        let entry = HistoryEntry::new("Создание папки", vec![UndoAction::directory(record)]);

        assert_eq!(entry.description(), "Создание папки");
        assert_eq!(entry.len(), 1);
        Ok(())
    }
}
