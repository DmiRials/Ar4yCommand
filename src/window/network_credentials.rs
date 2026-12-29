use std::{
    cell::{Cell, RefCell},
    io,
    path::{Path, PathBuf},
    rc::Rc,
};

use gtk::{gio, glib, prelude::*};
use zeroize::Zeroizing;

use crate::{
    locations::RemoteUri,
    settings::{
        NetworkCredential, Settings, lookup_system_password,
        network_keepass::{self, DatabaseAccess},
        store_system_password,
    },
};

#[derive(Default)]
pub(super) struct Manager {
    session: RefCell<Option<Session>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PromptDecision {
    UseSaved,
    Ask,
    Abort,
}

fn decide_prompt(first_ask: &Cell<bool>, asking: &Cell<bool>, has_saved: bool) -> PromptDecision {
    if first_ask.replace(false) && has_saved {
        PromptDecision::UseSaved
    } else if asking.replace(true) {
        PromptDecision::Abort
    } else {
        PromptDecision::Ask
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum MountOutcome {
    Mounted,
    AlreadyMounted,
    Failed(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum MountCompletion {
    Connected,
    StoreCredential,
    Failed(String),
}

fn complete_mount(
    outcome: MountOutcome,
    save_requested: bool,
    has_credential: bool,
) -> MountCompletion {
    match outcome {
        MountOutcome::Mounted if save_requested && has_credential => {
            MountCompletion::StoreCredential
        }
        MountOutcome::Mounted | MountOutcome::AlreadyMounted => MountCompletion::Connected,
        MountOutcome::Failed(error) => MountCompletion::Failed(error),
    }
}

struct Session {
    token: Rc<()>,
    unlocked: std::time::Instant,
    path: PathBuf,
    access: DatabaseAccess,
}

pub(super) struct UnlockedDatabase {
    pub(super) path: PathBuf,
    pub(super) access: DatabaseAccess,
}

impl Manager {
    pub(super) fn forget_master(&self) {
        self.session.borrow_mut().take();
    }

    fn cached_access(&self, path: &Path, keyfile: Option<&Path>) -> Option<DatabaseAccess> {
        self.session
            .borrow()
            .as_ref()
            .filter(|session| {
                session.path == path
                    && session.access.keyfile() == keyfile
                    && session.unlocked.elapsed().as_secs() < 900
            })
            .map(|session| session.access.clone())
    }

    pub(super) async fn lookup(
        self: &Rc<Self>,
        settings: &Settings,
        window: &gtk::ApplicationWindow,
        address: &RemoteUri,
    ) -> Option<NetworkCredential> {
        if settings.keepass_enabled() {
            if let Some(path) = settings.keepass_database() {
                let keyfile = settings.keepass_keyfile();
                match self
                    .keepass_lookup(settings, window, path, keyfile.as_deref(), address)
                    .await
                {
                    Ok(Some(credential)) => return Some(credential),
                    Ok(None) => {}
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => return None,
                    Err(error) => {
                        warning(
                            window,
                            crate::tr!("KeePass недоступен"),
                            crate::tr!("Не удалось получить пароль из выбранной базы."),
                            &error.to_string(),
                        )
                        .await;
                    }
                }
            }
        }
        if settings.keepass_enabled() && !settings.keepass_fallback() {
            return None;
        }
        lookup_system_password(address).await.ok().flatten()
    }

    pub(super) async fn store(
        self: &Rc<Self>,
        settings: &Settings,
        window: &gtk::ApplicationWindow,
        address: &RemoteUri,
        credential: &NetworkCredential,
    ) -> io::Result<()> {
        if !settings.password_store_chosen() {
            let Some(provider) = choose_provider(window).await else {
                return Ok(());
            };
            match provider {
                0..=2 => {
                    let path = match provider {
                        0 => network_keepass::default_path(),
                        1 => {
                            let Some(path) =
                                super::network_favorites::choose_keepass_database(window, true)
                                    .await
                            else {
                                return Ok(());
                            };
                            path
                        }
                        _ => {
                            let Some(path) =
                                super::network_favorites::choose_keepass_database(window, false)
                                    .await
                            else {
                                return Ok(());
                            };
                            path
                        }
                    };
                    let (path, access) = if provider == 2 || (provider == 0 && path.try_exists()?) {
                        let Some(database) = self.ensure_access(window, &path, None).await? else {
                            return Ok(());
                        };
                        (database.path, database.access)
                    } else {
                        let Some(created) = self.create(window, &path).await? else {
                            return Ok(());
                        };
                        created
                    };
                    settings.set_keepass_database(Some(&path));
                    settings.set_keepass_keyfile(access.keyfile());
                    settings.set_keepass_enabled(true);
                    settings.set_keepass_fallback(false);
                }
                3 => {
                    store_system_password(address, credential).await?;
                    settings.set_keepass_enabled(false);
                    return settings.save();
                }
                _ => return Ok(()),
            }
            settings.save()?;
        }
        let mut keepass_problem = None;
        if settings.keepass_enabled() {
            if let Some(path) = settings.keepass_database() {
                let keyfile = settings.keepass_keyfile();
                match self.ensure_access(window, &path, keyfile.as_deref()).await {
                    Ok(Some(database)) => {
                        persist_database_selection(settings, &database)?;
                        let path_for_save = database.path;
                        let access = database.access;
                        let address_for_save = address.clone();
                        let credential_for_save = credential.clone();
                        let saved = gio::spawn_blocking(move || {
                            network_keepass::store_password(
                                &path_for_save,
                                &access,
                                &address_for_save,
                                &credential_for_save,
                            )
                        })
                        .await
                        .unwrap_or_else(|_| {
                            Err(io::Error::other(crate::tr!(
                                "Сбой фонового сохранения KeePass."
                            )))
                        });
                        if saved.is_ok() {
                            return Ok(());
                        }
                        keepass_problem = Some(saved.unwrap_err().to_string());
                    }
                    Ok(None) => {
                        keepass_problem =
                            Some(crate::tr!("Мастер-пароль KeePass не введён.").into());
                    }
                    Err(error) => keepass_problem = Some(error.to_string()),
                }
            }
        }
        if settings.keepass_enabled() && !settings.keepass_fallback() {
            return Err(io::Error::other(
                keepass_problem.unwrap_or_else(|| crate::tr!("Не выбрана база KeePass").into()),
            ));
        }
        store_system_password(address, credential).await?;
        if let Some(problem) = keepass_problem {
            warning(
                window,
                crate::tr!("Пароль сохранён в системном хранилище"),
                crate::tr!("KeePass не использован. Пароль сохранён через Secret Service."),
                &problem,
            )
            .await;
        }
        Ok(())
    }

    pub(super) async fn create(
        self: &Rc<Self>,
        window: &gtk::ApplicationWindow,
        path: &Path,
    ) -> io::Result<Option<(PathBuf, DatabaseAccess)>> {
        if crate::settings::valid_keepass_path(path.to_str().unwrap_or_default()).is_none() {
            return Err(io::Error::other(crate::tr!(
                "Выберите локальный файл с расширением .kdbx."
            )));
        }
        let Some((path, access)) = ask_keepass_access(window, path, true, None).await? else {
            return Ok(None);
        };
        if crate::settings::valid_keepass_path(path.to_str().unwrap_or_default()).is_none() {
            return Err(io::Error::other(crate::tr!(
                "Выберите локальный файл с расширением .kdbx."
            )));
        }
        let key = access.clone();
        let target = path.clone();
        gio::spawn_blocking(move || network_keepass::create_database(&target, &key))
            .await
            .map_err(|_| io::Error::other(crate::tr!("Не удалось создать базу.")))??;
        self.remember(&path, &access);
        Ok(Some((path, access)))
    }

    pub(super) async fn unlock(
        self: &Rc<Self>,
        settings: &Settings,
        window: &gtk::ApplicationWindow,
    ) -> io::Result<()> {
        let path = settings.keepass_database().ok_or_else(|| {
            io::Error::other(crate::tr!("Выберите существующую базу KeePass .kdbx."))
        })?;
        let keyfile = settings.keepass_keyfile();
        let database = self
            .ensure_access(window, &path, keyfile.as_deref())
            .await?
            .ok_or_else(|| io::Error::other(crate::tr!("Доступ к KeePass не подтверждён.")))?;
        persist_database_selection(settings, &database)?;
        Ok(())
    }

    pub(super) async fn mount(
        self: &Rc<Self>,
        settings: &Settings,
        window: &gtk::ApplicationWindow,
        address: &RemoteUri,
    ) -> Result<(), String> {
        let saved = self.lookup(settings, window, address).await;
        let operation = gio::MountOperation::new();
        operation.set_anonymous(false);
        operation.set_password_save(gio::PasswordSave::Never);
        if let Some(credential) = &saved {
            apply_credential(&operation, credential);
        }

        let supplied = Rc::new(RefCell::new(None::<NetworkCredential>));
        let save_requested = Rc::new(Cell::new(false));
        let first_ask = Rc::new(Cell::new(true));
        let asking = Rc::new(Cell::new(false));
        let saved_for_signal = saved.clone();
        let supplied_for_signal = supplied.clone();
        let save_for_signal = save_requested.clone();
        let asking_for_signal = asking.clone();
        let window_for_signal = window.clone();
        connect_password_prompt(
            &operation,
            move |operation, message, default_user, default_domain, flags| {
                match decide_prompt(
                    first_ask.as_ref(),
                    asking_for_signal.as_ref(),
                    saved_for_signal.is_some(),
                ) {
                    PromptDecision::UseSaved => {
                        let credential = saved_for_signal
                            .clone()
                            .expect("saved credentials were selected");
                        apply_credential(operation, &credential);
                        supplied_for_signal.borrow_mut().replace(credential);
                        save_for_signal.set(false);
                        operation.reply(gio::MountOperationResult::Handled);
                        return;
                    }
                    PromptDecision::Abort => {
                        operation.reply(gio::MountOperationResult::Aborted);
                        return;
                    }
                    PromptDecision::Ask => {}
                }
                let operation = operation.clone();
                let supplied = supplied_for_signal.clone();
                let save_requested = save_for_signal.clone();
                let asking = asking_for_signal.clone();
                let window = window_for_signal.clone();
                let message = message.to_string();
                let default_user = default_user.to_string();
                let default_domain = default_domain.to_string();
                glib::spawn_future_local(async move {
                    let answer = ask_network_credential(
                        &window,
                        &message,
                        &default_user,
                        &default_domain,
                        flags,
                    )
                    .await;
                    asking.set(false);
                    match answer {
                        Some((credential, save)) => {
                            apply_credential(&operation, &credential);
                            supplied.borrow_mut().replace(credential);
                            save_requested.set(save);
                            operation.reply(gio::MountOperationResult::Handled);
                        }
                        None => operation.reply(gio::MountOperationResult::Aborted),
                    }
                });
            },
        );

        let outcome = match address
            .file()
            .mount_enclosing_volume_future(gio::MountMountFlags::NONE, Some(&operation))
            .await
        {
            Ok(()) => MountOutcome::Mounted,
            Err(error) if error.matches(gio::IOErrorEnum::AlreadyMounted) => {
                MountOutcome::AlreadyMounted
            }
            Err(error) => MountOutcome::Failed(error.to_string()),
        };

        let supplied_credential = supplied.borrow().clone();
        match complete_mount(outcome, save_requested.get(), supplied_credential.is_some()) {
            MountCompletion::Failed(error) => return Err(error),
            MountCompletion::Connected => {}
            MountCompletion::StoreCredential => {
                if let Some(credential) = supplied_credential {
                    if let Err(error) = self.store(settings, window, address, &credential).await {
                        warning(
                            window,
                            crate::tr!("Пароль не сохранён"),
                            crate::tr!("Подключение установлено. Проверьте настройки хранилища."),
                            &error.to_string(),
                        )
                        .await;
                    }
                }
            }
        }
        Ok(())
    }

    async fn keepass_lookup(
        self: &Rc<Self>,
        settings: &Settings,
        window: &gtk::ApplicationWindow,
        path: std::path::PathBuf,
        keyfile: Option<&Path>,
        address: &RemoteUri,
    ) -> io::Result<Option<NetworkCredential>> {
        for attempt in 0..2 {
            let cached = self.cached_access(&path, keyfile).is_some();
            let Some(database) = self.ensure_access(window, &path, keyfile).await? else {
                return Ok(None);
            };
            persist_database_selection(settings, &database)?;
            let path_for_read = database.path;
            let access = database.access;
            let address_for_read = address.clone();
            let result = gio::spawn_blocking(move || {
                network_keepass::lookup_accounts(&path_for_read, &access, &address_for_read)
            })
            .await
            .unwrap_or_else(|_| {
                Err(io::Error::other(crate::tr!(
                    "Сбой фонового чтения KeePass."
                )))
            });
            match result {
                Err(_) if cached && attempt == 0 => self.forget_master(),
                Ok(mut accounts) if accounts.len() > 1 => {
                    let dialog = gtk::Dialog::builder()
                        .title(crate::tr!("Учётная запись KeePass"))
                        .transient_for(window)
                        .modal(true)
                        .build();
                    let choices = gtk::ComboBoxText::new();
                    for account in &accounts {
                        let login = account
                            .username
                            .as_deref()
                            .unwrap_or(crate::tr!("Без логина"));
                        let label = account.domain.as_deref().map_or_else(
                            || login.to_owned(),
                            |domain| format!("{domain} / {login}"),
                        );
                        choices.append_text(&label);
                    }
                    choices.set_active(Some(0));
                    dialog.content_area().append(&choices);
                    dialog.add_button(crate::tr!("Ввести вручную"), gtk::ResponseType::Cancel);
                    dialog.add_button(crate::tr!("Выбрать"), gtk::ResponseType::Accept);
                    let response = dialog.run_future().await;
                    dialog.close();
                    let Some(index) = choices
                        .active()
                        .filter(|_| response == gtk::ResponseType::Accept)
                    else {
                        return Err(io::Error::from(io::ErrorKind::Interrupted));
                    };
                    return Ok(Some(accounts.swap_remove(index as usize)));
                }
                Ok(mut accounts) => return Ok(accounts.pop()),
                Err(error) => return Err(error),
            }
        }
        Err(io::Error::other(crate::tr!("KeePass не разблокирован.")))
    }

    pub(super) fn remember(self: &Rc<Self>, path: &Path, access: &DatabaseAccess) {
        let token = Rc::new(());
        let weak = Rc::downgrade(self);
        glib::timeout_add_seconds_local_once(900, {
            let token = token.clone();
            move || {
                if let Some(manager) = weak.upgrade() {
                    if manager
                        .session
                        .borrow()
                        .as_ref()
                        .is_some_and(|s| Rc::ptr_eq(&s.token, &token))
                    {
                        manager.forget_master();
                    }
                }
            }
        });
        *self.session.borrow_mut() = Some(Session {
            token,
            unlocked: std::time::Instant::now(),
            path: path.to_path_buf(),
            access: access.clone(),
        });
    }

    pub(super) async fn ensure_access(
        self: &Rc<Self>,
        window: &gtk::ApplicationWindow,
        path: &std::path::Path,
        keyfile: Option<&Path>,
    ) -> io::Result<Option<UnlockedDatabase>> {
        if let Some(access) = self.cached_access(path, keyfile) {
            return Ok(Some(UnlockedDatabase {
                path: path.to_path_buf(),
                access,
            }));
        }
        for _ in 0..3 {
            let Some((selected_path, access)) =
                ask_keepass_access(window, path, false, keyfile).await?
            else {
                return Ok(None);
            };
            let path_for_validate = selected_path.clone();
            let attempt = access.clone();
            let valid = gio::spawn_blocking(move || {
                network_keepass::validate_database(&path_for_validate, &attempt)
            })
            .await
            .unwrap_or_else(|_| {
                Err(io::Error::other(crate::tr!(
                    "Сбой фоновой проверки KeePass."
                )))
            });
            if valid.is_ok() {
                self.remember(&selected_path, &access);
                return Ok(Some(UnlockedDatabase {
                    path: selected_path,
                    access,
                }));
            }
            warning(
                window,
                crate::tr!("Не удалось открыть KeePass"),
                crate::tr!(
                    "Проверьте мастер-пароль, keyfile и формат базы KDBX4. Попробуйте ещё раз."
                ),
                &valid.unwrap_err().to_string(),
            )
            .await;
        }
        Err(io::Error::other(crate::tr!("KeePass не разблокирован.")))
    }
}

fn persist_database_selection(settings: &Settings, database: &UnlockedDatabase) -> io::Result<()> {
    let changed = settings.keepass_database().as_deref() != Some(database.path.as_path())
        || settings.keepass_keyfile().as_deref() != database.access.keyfile()
        || !settings.keepass_enabled();
    if !changed {
        return Ok(());
    }
    settings.set_keepass_database(Some(&database.path));
    settings.set_keepass_keyfile(database.access.keyfile());
    settings.set_keepass_enabled(true);
    settings.save()
}

fn connect_password_prompt(
    operation: &gio::MountOperation,
    prompt: impl Fn(&gio::MountOperation, &str, &str, &str, gio::AskPasswordFlags) + 'static,
) {
    operation.connect_ask_password(move |op, message, user, domain, flags| {
        // The default handler schedules UNHANDLED before the GTK dialog can answer.
        op.stop_signal_emission_by_name("ask-password");
        prompt(op, message, user, domain, flags);
    });
}

#[test]
fn async_password_prompt_waits_for_explicit_reply() {
    let context = glib::MainContext::new();
    context
        .with_thread_default(|| {
            let op = gio::MountOperation::new();
            let replies = Rc::new(RefCell::new(Vec::new()));
            let events = replies.clone();
            op.connect_reply(move |_, result| events.borrow_mut().push(result));
            connect_password_prompt(&op, |_, _, _, _, _| {});
            op.emit_by_name::<()>(
                "ask-password",
                &[&"SMB", &"", &"", &gio::AskPasswordFlags::NEED_PASSWORD],
            );
            while context.iteration(false) {}
            assert!(replies.borrow().is_empty());
            op.reply(gio::MountOperationResult::Handled);
            assert_eq!(*replies.borrow(), [gio::MountOperationResult::Handled]);
        })
        .unwrap();
}

fn apply_credential(operation: &gio::MountOperation, credential: &NetworkCredential) {
    operation.set_username(credential.username.as_deref());
    operation.set_domain(credential.domain.as_deref());
    operation.set_password(Some(&credential.password));
    operation.set_password_save(gio::PasswordSave::Never);
}

async fn choose_provider(window: &gtk::ApplicationWindow) -> Option<u32> {
    let dialog = gtk::Dialog::builder()
        .title(crate::tr!("Хранение паролей SMB и SFTP"))
        .transient_for(window)
        .modal(true)
        .default_width(460)
        .build();
    let content = dialog.content_area();
    content.set_spacing(10);
    content.set_margin_top(16);
    content.set_margin_bottom(16);
    content.set_margin_start(16);
    content.set_margin_end(16);
    let list = gtk::ComboBoxText::new();
    for label in [
        crate::tr!("Встроенная база KeePass"),
        crate::tr!("Создать базу KeePass в другой папке…"),
        crate::tr!("Подключить существующую базу KeePass…"),
        crate::tr!("Системное хранилище Secret Service"),
    ] {
        list.append_text(label);
    }
    list.set_active(Some(0));
    content.append(&list);
    let keepass_path = network_keepass::default_path();
    let keepass_path = keepass_path.display();
    content.append(&gtk::Label::builder().wrap(true).xalign(0.0).label(crate::trf!("Выбор сохранится для следующих подключений. KeePassXC устанавливать не требуется.\nВстроенная база — {}", keepass_path)).build());
    if gio::AppInfo::default_for_uri_scheme("appstream").is_some() {
        content.append(&gtk::LinkButton::with_label(
            "appstream://org.keepassxc.KeePassXC",
            crate::tr!("KeePassXC в магазине приложений"),
        ));
    }
    dialog.add_button(crate::tr!("Не сохранять"), gtk::ResponseType::Cancel);
    dialog.add_button(crate::tr!("Продолжить"), gtk::ResponseType::Accept);
    let answer = dialog.run_future().await;
    dialog.close();
    list.active()
        .filter(|_| answer == gtk::ResponseType::Accept)
}

pub(super) async fn ask_keepass_access(
    window: &gtk::ApplicationWindow,
    path: &std::path::Path,
    creating: bool,
    default_keyfile: Option<&Path>,
) -> io::Result<Option<(PathBuf, DatabaseAccess)>> {
    let dialog = gtk::Dialog::builder()
        .title(if creating {
            crate::tr!("Создать базу KeePass")
        } else {
            crate::tr!("Доступ к KeePass")
        })
        .transient_for(window)
        .modal(true)
        .default_width(520)
        .build();
    dialog.add_button(crate::tr!("Отмена"), gtk::ResponseType::Cancel);
    dialog
        .add_button(
            if creating {
                crate::tr!("Создать")
            } else {
                crate::tr!("Разблокировать")
            },
            gtk::ResponseType::Accept,
        )
        .add_css_class("suggested-action");
    dialog.set_default_response(gtk::ResponseType::Accept);
    let content = dialog.content_area();
    content.set_spacing(8);
    content.set_margin_top(12);
    content.set_margin_bottom(12);
    content.set_margin_start(12);
    content.set_margin_end(12);
    let database_path = Rc::new(RefCell::new(path.to_path_buf()));
    let detail = gtk::Label::builder()
        .label(crate::trf!("База: {}", path.to_string_lossy()))
        .xalign(0.0)
        .hexpand(true)
        .ellipsize(gtk::pango::EllipsizeMode::Middle)
        .build();
    let database_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    database_row.append(&detail);
    let choose_database = gtk::Button::with_label(crate::tr!("Выбрать базу…"));
    let choose_window = window.clone();
    let choose_detail = detail.clone();
    let choose_path = database_path.clone();
    choose_database.connect_clicked(move |_| {
        let window = choose_window.clone();
        let detail = choose_detail.clone();
        let database_path = choose_path.clone();
        glib::spawn_future_local(async move {
            if let Some(path) =
                super::network_favorites::choose_keepass_database(&window, creating).await
            {
                detail.set_text(&crate::trf!("База: {}", path.to_string_lossy()));
                *database_path.borrow_mut() = path;
            }
        });
    });
    database_row.append(&choose_database);
    let password = gtk::PasswordEntry::builder()
        .placeholder_text(crate::tr!(
            "Мастер-пароль (можно оставить пустым при keyfile)"
        ))
        .activates_default(true)
        .show_peek_icon(true)
        .build();
    password.update_property(&[gtk::accessible::Property::Label(crate::tr!(
        "Мастер-пароль KeePass"
    ))]);
    let keyfile = gtk::Entry::builder()
        .placeholder_text(crate::tr!("/путь/к/keyfile (необязательно)"))
        .hexpand(true)
        .build();
    if let Some(path) = default_keyfile {
        keyfile.set_text(&path.to_string_lossy());
    }
    let browse = gtk::Button::with_label(crate::tr!("Выбрать keyfile…"));
    {
        let window = window.clone();
        let keyfile = keyfile.clone();
        browse.connect_clicked(move |_| {
            let window = window.clone();
            let keyfile = keyfile.clone();
            glib::spawn_future_local(async move {
                if let Some(path) = super::network_favorites::choose_keepass_keyfile(&window).await
                {
                    keyfile.set_text(&path.to_string_lossy());
                }
            });
        });
    }
    let keyfile_row = gtk::Box::new(gtk::Orientation::Horizontal, 6);
    keyfile_row.append(&keyfile);
    keyfile_row.append(&browse);
    let note = gtk::Label::builder()
        .label(if creating {
            crate::tr!("Укажите мастер-пароль, существующий keyfile или оба компонента. Пароль — не менее 12 символов; без пароля используется только keyfile.")
        } else {
            crate::tr!("Можно использовать мастер-пароль, keyfile или оба компонента. Данные остаются в памяти до 15 минут.")
        })
        .xalign(0.0)
        .wrap(true)
        .build();
    content.append(&database_row);
    content.append(&password);
    let repeat = gtk::PasswordEntry::builder()
        .placeholder_text(crate::tr!("Повторите мастер-пароль"))
        .activates_default(true)
        .build();
    if creating {
        content.append(&repeat);
    }
    content.append(&keyfile_row);
    content.append(&note);
    password.grab_focus();
    let response = loop {
        let answer = dialog.run_future().await;
        if answer != gtk::ResponseType::Accept {
            break answer;
        }
        let password_text = password.text().to_string();
        let keyfile_text = keyfile.text().trim().to_string();
        let keyfile_path = (!keyfile_text.is_empty()).then(|| PathBuf::from(&keyfile_text));
        let selected_database = database_path.borrow().clone();
        if password_text.is_empty() && keyfile_path.is_none() {
            note.set_text(crate::tr!("Введите мастер-пароль или выберите keyfile."));
        } else if password_text.len() > 1024 {
            note.set_text(crate::tr!(
                "Мастер-пароль должен быть не длиннее 1024 байтов."
            ));
        } else if creating && !password_text.is_empty() && password_text.chars().count() < 12 {
            note.set_text(crate::tr!(
                "Мастер-пароль должен содержать не менее 12 символов."
            ));
        } else if creating && password_text != repeat.text() {
            note.set_text(crate::tr!("Пароли не совпадают."));
        } else if creating
            && crate::settings::valid_keepass_path(selected_database.to_str().unwrap_or_default())
                .is_none()
        {
            note.set_text(crate::tr!("Выберите локальный файл с расширением .kdbx."));
        } else if creating && selected_database.try_exists().unwrap_or(false) {
            note.set_text(crate::tr!(
                "Файл базы уже существует. Выберите другое имя или подключите существующую базу."
            ));
        } else if keyfile_path.as_ref().is_some_and(|path| {
            crate::settings::valid_keepass_keyfile_path(path.to_str().unwrap_or_default()).is_none()
                || !std::fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_file())
        }) {
            note.set_text(crate::tr!("Выберите существующий локальный keyfile."));
        } else {
            break answer;
        }
    };
    repeat.set_text("");
    let password_value = password.text().to_string();
    let keyfile_text = keyfile.text().trim().to_string();
    let keyfile = (!keyfile_text.is_empty()).then(|| PathBuf::from(keyfile_text));
    let selected_database = database_path.borrow().clone();
    password.set_text("");
    dialog.close();
    let password = Zeroizing::new(password_value);
    if response != gtk::ResponseType::Accept {
        return Ok(None);
    }
    let access = DatabaseAccess::new(password, keyfile).map_err(|_| {
        io::Error::other(crate::tr!(
            "Укажите мастер-пароль, существующий keyfile или оба компонента."
        ))
    })?;
    Ok(Some((selected_database, access)))
}

async fn ask_network_credential(
    window: &gtk::ApplicationWindow,
    message: &str,
    default_user: &str,
    default_domain: &str,
    flags: gio::AskPasswordFlags,
) -> Option<(NetworkCredential, bool)> {
    let dialog = gtk::Dialog::builder()
        .title(crate::tr!("Пароль сетевого подключения"))
        .transient_for(window)
        .modal(true)
        .default_width(460)
        .build();
    dialog.add_button(crate::tr!("Отмена"), gtk::ResponseType::Cancel);
    dialog
        .add_button(crate::tr!("Подключиться"), gtk::ResponseType::Accept)
        .add_css_class("suggested-action");
    dialog.set_default_response(gtk::ResponseType::Accept);
    let content = dialog.content_area();
    content.set_spacing(8);
    content.set_margin_top(12);
    content.set_margin_bottom(12);
    content.set_margin_start(12);
    content.set_margin_end(12);
    let detail = gtk::Label::builder()
        .label(if message.is_empty() {
            crate::tr!("Введите учетные данные для подключения.")
        } else {
            message
        })
        .xalign(0.0)
        .wrap(true)
        .build();
    content.append(&detail);
    let username = gtk::Entry::builder()
        .placeholder_text(crate::tr!("Имя пользователя"))
        .text(default_user)
        .build();
    username.update_property(&[gtk::accessible::Property::Label(crate::tr!(
        "Имя пользователя"
    ))]);
    let domain = gtk::Entry::builder()
        .placeholder_text(crate::tr!("Домен (необязательно)"))
        .text(default_domain)
        .build();
    domain.update_property(&[gtk::accessible::Property::Label(crate::tr!("Домен"))]);
    let password = gtk::PasswordEntry::builder()
        .placeholder_text(crate::tr!("Пароль"))
        .activates_default(true)
        .show_peek_icon(true)
        .build();
    password.update_property(&[gtk::accessible::Property::Label(crate::tr!("Пароль"))]);
    content.append(&username);
    if flags.contains(gio::AskPasswordFlags::NEED_DOMAIN) {
        content.append(&domain);
    }
    content.append(&password);
    let save =
        gtk::CheckButton::with_label(crate::tr!("Сохранить пароль для следующих подключений"));
    save.set_active(true);
    content.append(&save);
    username.grab_focus();
    loop {
        if dialog.run_future().await != gtk::ResponseType::Accept {
            dialog.close();
            return None;
        }
        let password_text = password.text().to_string();
        if password_text.is_empty() || password_text.len() > 4096 {
            warning(
                window,
                crate::tr!("Проверьте пароль"),
                crate::tr!("Пароль не должен быть пустым и не может превышать 4096 байтов."),
                "",
            )
            .await;
            password.grab_focus();
            continue;
        }
        let credential = NetworkCredential {
            username: (!username.text().is_empty()).then(|| username.text().to_string()),
            domain: (!domain.text().is_empty()).then(|| domain.text().to_string()),
            password: Zeroizing::new(password_text),
        };
        password.set_text("");
        dialog.close();
        return Some((credential, save.is_active()));
    }
}

async fn warning(window: &gtk::ApplicationWindow, title: &str, text: &str, detail: &str) {
    let dialog = gtk::MessageDialog::builder()
        .title(title)
        .transient_for(window)
        .modal(true)
        .text(text)
        .secondary_text(detail)
        .message_type(gtk::MessageType::Warning)
        .build();
    dialog.add_button(crate::tr!("Готово"), gtk::ResponseType::Close);
    dialog.run_future().await;
    dialog.close();
}

#[cfg(test)]
mod mount_decision_tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn saved_credentials_are_tried_once_before_asking_again() {
        let first_ask = Cell::new(true);
        let asking = Cell::new(false);

        assert_eq!(
            decide_prompt(&first_ask, &asking, true),
            PromptDecision::UseSaved
        );
        assert_eq!(
            decide_prompt(&first_ask, &asking, true),
            PromptDecision::Ask
        );
    }

    #[test]
    fn concurrent_password_prompts_are_aborted() {
        let first_ask = Cell::new(true);
        let asking = Cell::new(false);

        assert_eq!(
            decide_prompt(&first_ask, &asking, false),
            PromptDecision::Ask
        );
        assert_eq!(
            decide_prompt(&first_ask, &asking, false),
            PromptDecision::Abort
        );
    }

    #[test]
    fn successful_first_mount_stores_requested_credentials() {
        assert_eq!(
            complete_mount(MountOutcome::Mounted, true, true),
            MountCompletion::StoreCredential
        );
    }

    #[test]
    fn already_mounted_reconnection_does_not_store_credentials() {
        assert_eq!(
            complete_mount(MountOutcome::AlreadyMounted, true, true),
            MountCompletion::Connected
        );
    }

    #[test]
    fn cancelled_mount_does_not_store_credentials() {
        assert_eq!(
            complete_mount(
                MountOutcome::Failed("Operation was cancelled".into()),
                true,
                true
            ),
            MountCompletion::Failed("Operation was cancelled".into())
        );
    }

    #[test]
    fn unreachable_nas_returns_the_mount_error() {
        assert_eq!(
            complete_mount(
                MountOutcome::Failed("Host is unreachable".into()),
                true,
                true
            ),
            MountCompletion::Failed("Host is unreachable".into())
        );
    }
}
