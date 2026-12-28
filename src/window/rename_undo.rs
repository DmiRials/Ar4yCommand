use super::{Commander, file_menu};
use crate::file_commands::{HistoryEntry, RenameReport};
use gtk::{gio, prelude::*};
use std::{io, rc::Rc};

pub(super) const ACTION: &str = "undo";
pub(super) const REDO_ACTION: &str = "redo";

fn ready(state: &Commander) -> bool {
    !state.file_operations_busy() && !state.workspaces.is_restoring()
}

fn set_enabled(state: &Commander, id: &str, enabled: bool) {
    if let Some(action) = state
        .window
        .upgrade()
        .and_then(|window| window.lookup_action(id))
        .and_downcast::<gio::SimpleAction>()
    {
        action.set_enabled(enabled);
    }
}

pub(super) fn update_action(state: &Commander) {
    let history = state.operation_history.borrow();
    let enabled = ready(state);
    set_enabled(state, ACTION, enabled && history.can_undo());
    set_enabled(state, REDO_ACTION, enabled && history.can_redo());
}

pub(super) fn record(state: &Commander, entry: HistoryEntry) {
    state.operation_history.borrow_mut().record(entry);
    update_action(state);
}

pub(super) fn perform(
    state: &Rc<Commander>,
    title: &str,
    op: impl FnOnce() -> io::Result<RenameReport> + Send + 'static,
) {
    file_menu::run(state, title, op, |state, title, report| {
        let RenameReport {
            changed,
            undo,
            error,
        } = report;
        let can_undo = !undo.is_empty();
        if changed != 0 && can_undo {
            record(state, HistoryEntry::rename(title.to_owned(), undo));
        }
        let message = if changed == 0 && error.is_none() {
            crate::tr!("Имена не изменились.").to_owned()
        } else if can_undo {
            crate::trf!(
                "Переименовано: {changed}. Ctrl+Z — отменить, Ctrl+Shift+Z — повторить.",
                changed = changed
            )
        } else {
            crate::trf!("Переименовано: {changed}.", changed = changed)
        };
        state.set_status(&message);
        if let Some(error) = error {
            state.show_error(title, &format!("{message}\n{error}"), true);
        }
    });
}

pub(super) fn confirm(state: &Rc<Commander>, redo: bool) {
    if !ready(state) {
        state.set_status(crate::tr!("Дождитесь завершения текущей операции."));
        return;
    }
    let history = state.operation_history.borrow();
    let entry = if redo {
        history.peek_redo()
    } else {
        history.peek_undo()
    };
    let Some(entry) = entry else {
        state.set_status(if redo {
            crate::tr!("Нет операции для повтора.")
        } else {
            crate::tr!("Нет операции для отмены.")
        });
        return;
    };
    let description = entry.description().to_owned();
    let count = entry.len();
    drop(history);

    let (title, caption, detail) = if redo {
        (
            crate::tr!("Повторить операцию?"),
            crate::tr!("Повторить"),
            format!(
                "{}\n{}\n\n{}",
                crate::trf!(
                    "Повторить операцию «{description}»?",
                    description = description
                ),
                crate::trf!("Объектов: {count}", count = count),
                crate::tr!(
                    "Если объект изменился или имя уже занято, повтор будет остановлен без перезаписи."
                )
            ),
        )
    } else {
        (
            crate::tr!("Отменить операцию?"),
            crate::tr!("Отменить"),
            format!(
                "{}\n{}\n\n{}",
                crate::trf!(
                    "Отменить операцию «{description}»?",
                    description = description
                ),
                crate::trf!("Объектов: {count}", count = count),
                crate::tr!(
                    "Если объект изменился или имя уже занято, отмена остановится без удаления чужих данных."
                )
            ),
        )
    };
    let weak = Rc::downgrade(state);
    state.confirm(title, &detail, caption, false, false, move || {
        let Some(state) = weak.upgrade() else {
            return;
        };
        if !ready(&state) {
            state.set_status(crate::tr!("Дождитесь завершения текущей операции."));
            return;
        }
        let entry = {
            let mut history = state.operation_history.borrow_mut();
            if redo {
                history.take_redo()
            } else {
                history.take_undo()
            }
        };
        let Some(entry) = entry else {
            state.set_status(if redo {
                crate::tr!("Нет операции для повтора.")
            } else {
                crate::tr!("Нет операции для отмены.")
            });
            return;
        };
        let operation_title = if redo {
            crate::tr!("Повтор операции")
        } else {
            crate::tr!("Отмена операции")
        };
        file_menu::run(
            &state,
            operation_title,
            move || {
                let mut entry = entry;
                let result = if redo { entry.redo() } else { entry.undo() };
                Ok((entry, result))
            },
            move |state, title, (entry, result)| {
                let result = {
                    let mut history = state.operation_history.borrow_mut();
                    if redo {
                        history.finish_redo(entry, result)
                    } else {
                        history.finish_undo(entry, result)
                    }
                };
                state.update_buttons();
                match result {
                    Ok(count) if redo => state
                        .set_status(&crate::trf!("Повторено действий: {count}.", count = count)),
                    Ok(count) => {
                        state.set_status(&crate::trf!("Отменено действий: {count}.", count = count))
                    }
                    Err(error) => {
                        state.set_status(if redo {
                            crate::tr!("Не удалось повторить операцию.")
                        } else {
                            crate::tr!("Не удалось отменить операцию.")
                        });
                        state.show_error(title, &error.to_string(), true);
                    }
                }
            },
        );
    });
}
