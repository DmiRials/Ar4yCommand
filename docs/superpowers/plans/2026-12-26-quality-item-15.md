# Пункт 15: архитектура и качество — план реализации

> **Для исполнителя:** REQUIRED SUB-SKILL: использовать `executing-plans` и выполнять задачи последовательно. Шаги отмечены чекбоксами.

**Цель:** закрыть пункт 15 дорожной карты: расширить регрессионные тесты файловых операций, защитить релизные артефакты проверкой зависимостей, контрольными суммами и provenance, доказать воспроизводимость исходного архива и разделить `src/files.rs` и `src/window.rs` на доменные модули без изменения поведения.

**Архитектура:** существующий публичный API модулей `files` и `window` сохраняется через реэкспорт из корневых файлов. Метаданные файлов выделяются в `src/files/metadata.rs`, операции копирования и перемещения — в `src/files/transfer.rs`; задания и их выполнение окна — в `src/window/jobs.rs`, сборка оболочки — в `src/window/shell.rs`. Релизные shell-скрипты проверяются отдельным самотестом и вызываются из GitHub Actions.

**Технологии:** Rust 1.88+, Cargo, Unix shell, `sha256sum`, `git archive`, `gzip`, GitHub Actions, `cargo-audit`, GitHub artifact attestations.

**Основание:** пункт 15 в `ROADMAP.md`.

## Глобальные ограничения

- Работать в текущей ветке `codex/v0.3.3-local`; новый worktree не создавать.
- Не менять версию `0.3.3`.
- Не подключаться к `10.0.0.160` и `10.0.0.131`.
- Не выполнять commit, push или публикацию релиза без отдельной команды пользователя.
- Публичные и crate-видимые имена, используемые соседними модулями, сохранить.
- Не заявлять о побитовой воспроизводимости DEB/RPM/Flatpak/AppImage: гарантируется только детерминированный исходный архив.

---

### Task 1: Регрессионные тесты файловых операций и отмены переименования

**Файлы:**
- Modify: `src/files/tests.rs`
- Modify: `src/file_commands/rename_undo.rs`

**Интерфейсы:**
- Использует существующие `copy_with_conflicts`, `copy_staged`, `move_selected`, `read_comment`, `write_comment`, `read_label`, `write_label`, `FileIdentity`, `DirectoryIdentity`, `TransferControl`, `CopyIntent`, `CopyChoice`.
- Использует `rename`, `RenameUndo::revert`, `RenameUndo::len`, `Selected`.

- [ ] **Step 1: Добавить тест конфликта имён с пробелами и не-UTF-8**

В `src/files/tests.rs` добавить тест, создающий исходник и существующий файл с байтовым именем `report space-\xff.txt`. Для `CopyChoice::KeepBoth` проверить, что оригинал назначения не изменён, а новая копия получила имя `report space-\xff (копия 1).txt` и правильное содержимое.

```rust
let source = root.path().join(OsString::from_vec(b"report space-\xff.txt".to_vec()));
fs::write(&source, b"new")?;
fs::write(target.join(&name), b"old")?;
assert!(copy(CopyChoice::KeepBoth)?);
assert_eq!(fs::read(target.join(OsString::from_vec(
    b"report space-\xff (\xd0\xba\xd0\xbe\xd0\xbf\xd0\xb8\xd1\x8f 1).txt".to_vec(),
)))?, b"new");
```

- [ ] **Step 2: Добавить тест переноса xattr, комментария и метки для специальных имён**

Создать исходный каталог с пробелом и не-UTF-8 байтом, внутри — файл и жёсткую ссылку на него с такими же специальными именами. Записать `user.fixture`, комментарий и метку, вызвать `copy_staged(..., CopyIntent::Ordinary, true, ...)`, затем проверить: содержимое, одинаковый inode у файла и ссылки, `user.fixture`, комментарий и метку в опубликованном назначении.

- [ ] **Step 3: Добавить тест отмены переименования**

В `src/file_commands/rename_undo.rs` переименовать файл с исходным именем `old name-\xff` в `"new name.txt"`, вызвать `undo.revert()` и проверить восстановление исходных байтов имени, удаление нового имени и сохранение inode. Отдельно проверить, что занятое старое имя с пробелом и не-UTF-8 блокирует всю партию и оставляет `undo.len()` неизменным.

- [ ] **Step 4: Запустить целевые тесты**

Run:

```sh
cargo test --locked files::tests
cargo test --locked file_commands::rename_undo::tests
```

Expected: все тесты компилируются и проходят; новые сценарии подтверждают существующую корректность и защищают её от регрессий.

---

### Task 2: Безопасные контрольные суммы, `cargo audit`, provenance и воспроизводимость

**Файлы:**
- Modify: `Cargo.lock`
- Create: `.cargo/audit.toml`
- Create: `packaging/generate-checksums.sh`
- Create: `packaging/verify-checksums.sh`
- Create: `packaging/test-release-scripts.sh`
- Create: `packaging/build-source-archive.sh`
- Create: `packaging/verify-source-archive.sh`
- Modify: `.github/workflows/build.yml`
- Create: `docs/quality.md`

**Интерфейсы:**
- `packaging/generate-checksums.sh DIRECTORY` детерминированно создаёт `DIRECTORY/SHA256SUMS`.
- `packaging/verify-checksums.sh DIRECTORY` проверяет формат, отсутствие дублей и небезопасных имён, полноту списка и совпадение SHA-256.
- `packaging/build-source-archive.sh OUTPUT` создаёт детерминированный `.tar.gz`.
- `packaging/verify-source-archive.sh` дважды собирает архив и сравнивает файлы через `cmp`.

- [ ] **Step 1: Написать самотест релизных скриптов первым**

В `packaging/test-release-scripts.sh` создать временный каталог с несколькими артефактами. Проверить:

```sh
sh "$scripts/generate-checksums.sh" "$dir"
sh "$scripts/verify-checksums.sh" "$dir"
cp "$dir/SHA256SUMS" "$first"
sh "$scripts/generate-checksums.sh" "$dir"
cmp "$first" "$dir/SHA256SUMS"
```

Затем по очереди подменять manifest и ожидать ненулевой код возврата для: изменённого файла, верхнего регистра hex, одного пробела вместо двух, пути `../escape`, дубля имени, записи `SHA256SUMS` о самом себе, отсутствующего файла и лишнего файла в каталоге. Запустить `sh packaging/test-release-scripts.sh` и убедиться, что тест падает из-за отсутствующих скриптов.

- [ ] **Step 2: Реализовать генератор и проверку SHA-256**

`generate-checksums.sh` должен:

1. Принимать ровно один существующий каталог.
2. Формировать отсортированный `LC_ALL=C` список обычных файлов верхнего уровня, исключая `SHA256SUMS`.
3. Писать строки через `sha256sum -- "$name"` во временный файл и атомарно заменять manifest.
4. Отказываться от пустого списка файлов.

`verify-checksums.sh` должен:

1. Принимать ровно один каталог и читать только обычный `SHA256SUMS`, не символическую ссылку.
2. Принимать только строки `64 lowercase hex + два пробела + [A-Za-z0-9][A-Za-z0-9._+-]*`.
3. Запрещать `SHA256SUMS`, `..`, `/`, управляющие символы, дубли и пустой manifest.
4. Проверять отсутствие симлинков среди перечисленных файлов.
5. Сравнивать отсортированный manifest с фактическим списком всех элементов каталога, кроме `SHA256SUMS`.
6. Независимо вычислять SHA-256 каждого файла и сравнивать с manifest.

- [ ] **Step 3: Реализовать детерминированный исходный архив**

`build-source-archive.sh` получает версию из `Cargo.toml`, создаёт tar через

```sh
git archive --format=tar --prefix="ar4ycommander-$version/" HEAD > "$tar_tmp"
gzip -n -9 -c "$tar_tmp" > "$output_tmp"
```

и атомарно перемещает результат в `OUTPUT`. `verify-source-archive.sh` вызывает сборщик дважды во временном каталоге, проверяет `gzip -t` и сравнивает архивы через `cmp`.

- [ ] **Step 4: Устранить находки аудита**

Обновить прямую зависимость `serde_json` до исправленной версии `>=1.0.157` командой `cargo update -p serde_json --precise 1.0.157` и проверить, что `Cargo.lock` не изменил версию проекта. Для предупреждения `RUSTSEC-2026-0543` о ненадобном `chrono`, приходящем только через `keepass 0.8.7`, добавить в `.cargo/audit.toml` явное исключение с комментарием о причине и отсутствии исправленной версии. Запустить `cargo audit` и зафиксировать успешный результат.

- [ ] **Step 5: Встроить проверки в CI и релиз**

В `.github/workflows/build.yml`:

- добавить job `audit`, который после checkout запускает `rustsec/audit-check@69366f33c96575abad1ee0dba8212993eecbe998` с `token: ${{ secrets.GITHUB_TOKEN }}`;
- включить `sh packaging/test-release-scripts.sh` и `sh packaging/verify-source-archive.sh` в обычную проверку;
- в RPM job заменить прямой `git archive` на `packaging/build-source-archive.sh`;
- в release job выдать права `contents: write`, `id-token: write`, `attestations: write`;
- заменить `git archive` и `sha256sum -- *` на `build-source-archive.sh`, `generate-checksums.sh`, `verify-checksums.sh`;
- после проверки checksums и до `gh release create` добавить `actions/attest-build-provenance@4d101475d8b20a2381f78447822ac1eab6504dd8` с `subject-checksums: release/SHA256SUMS`.

- [ ] **Step 6: Проверить скрипты, архив и аудит**

Run:

```sh
sh packaging/test-release-scripts.sh
sh packaging/verify-source-archive.sh
cargo audit
```

Expected: самотест проходит, два архива побайтно совпадают, `cargo audit` завершается с кодом 0.

---

### Task 3: Разделить `src/files.rs` на доменные модули

**Файлы:**
- Create: `src/files/metadata.rs`
- Create: `src/files/transfer.rs`
- Modify: `src/files.rs`
- Modify: `src/files/tests.rs` только для импортов, если потребуется

**Интерфейсы:**
- Consumes: `FileIdentity`, `DirectoryIdentity`, `display` из корня `files`.
- Produces: корень `files` сохраняет все существующие `pub`/`pub(crate)` реэкспорты: метаданные (`COMMENT_LIMIT`, `LABEL_LIMIT`, `normalize_label`, `read_comment`, `write_comment`, `read_label`, `write_label`), операции (`move_selected`, `copy_with_conflicts`, `copy_name`, `staging_dir`, `publish`, `publish_copy`, `verify_copied_file`) и типы (`CopyProgress`, `StageRecorder`, `TransferControl`, `CopyChoice`, `CopyConflict`, `CopyIntent`).

- [ ] **Step 1: Зафиксировать поведение на текущих тестах**

Run: `cargo test --locked`

Expected: 199+ тестов проходят до рефакторинга.

- [ ] **Step 2: Вынести метаданные**

Перенести в `src/files/metadata.rs` константы и функции комментариев, меток, `comment_file`, `copy_comment`, `copy_label`, `label_errno`, `xattr_names`, `posix_acl`, `preserve_move_metadata`. Оставить `preserve_move_metadata` видимой `transfer`, а `label_errno` — доступной тестам через корень. В `src/files.rs` объявить `mod metadata;` и реэкспортировать публичные и crate-видимые имена.

- [ ] **Step 3: Вынести копирование и перемещение**

Перенести в `src/files/transfer.rs` `publish`, `destination_for`, `move_into`, `move_selected`, `tree_snapshot`, типы `CopyProgress`/`StageRecorder`/`TransferControl`/`CopyChoice`/`CopyConflict`/`CopyIntent`, `copy_with_conflicts`, `copy_staged`, `copy_name`, `stage_copy`, `check_cancel`, `publish_copy`, `rename_unsupported`, `CopyTree`, `same_source`, `source_changed`, `verify_copied_file`, `verify_bytes`, `copy_entry`. Импортировать метаданные из `super::metadata`; корень файла реэкспортирует прежние имена.

- [ ] **Step 4: Удалить ставшие ненужными импорты и проверить**

Run:

```sh
cargo fmt --check
cargo test --locked
cargo clippy --locked --all-targets -- -D warnings
```

Expected: публичный API не изменился, все тесты проходят, предупреждений нет.

---

### Task 4: Разделить `src/window.rs` на доменные модули

**Файлы:**
- Create: `src/window/jobs.rs`
- Create: `src/window/shell.rs`
- Modify: `src/window.rs`
- Modify: `src/window/*.rs` только для импортов/видимости, если потребуется

**Интерфейсы:**
- `jobs.rs` владеет `Job`, `JobError`, `Report`, `Failure`, `JobItem`, `FileProgress`, `QueuedCopy`, `JobHistory`, `JobProgress`, `run_all`.
- `shell.rs` владеет `build`, `style_menu`, `action_button`.
- Корень `window` реэкспортирует эти имена для существующих дочерних модулей с `use super::*`.

- [ ] **Step 1: Вынести задания**

Создать `src/window/jobs.rs`, перенести туда блок от `enum Job` до конца `run_all`. Сделать типы, поля, варианты и методы, используемые соседними модулями, видимыми `pub(super)`. В `src/window.rs` оставить `mod jobs;` и `pub(super) use jobs::{...};`.

- [ ] **Step 2: Проверить задания**

Run:

```sh
cargo fmt --check
cargo test --locked
cargo clippy --locked --all-targets -- -D warnings
```

Expected: сборка и тесты проходят без изменения поведения.

- [ ] **Step 3: Вынести сборку оболочки**

Создать `src/window/shell.rs`, перенести `build`, `style_menu`, `action_button`. Поля `Commander`, инициализируемые в `build`, сделать `pub(super)`. В корне оставить `mod shell; pub use shell::build;`.

- [ ] **Step 4: Проверить оболочку**

Run:

```sh
cargo fmt --check
cargo test --locked
cargo clippy --locked --all-targets -- -D warnings
```

Expected: `window::build` доступен из `main.rs`, все тесты проходят, предупреждений нет.

---

### Task 5: Документация и финальная проверка

**Файлы:**
- Modify: `ROADMAP.md`
- Modify: `CHANGELOG.md`
- Modify: `README.md`
- Verify: `docs/quality.md`

**Интерфейсы:**
- Документация фиксирует только фактически проверенные гарантии и команды.

- [ ] **Step 1: Описать качество и воспроизводимость**

В `docs/quality.md` описать `cargo audit`, политику исключения `RUSTSEC-2026-0543`, проверку `SHA256SUMS`, provenance и границы воспроизводимости: исходный tar.gz детерминирован; бинарные пакеты не заявляются побайтно воспроизводимыми. В README в разделе «Проверки» добавить ссылку и новые команды.

- [ ] **Step 2: Отметить выполнение только после зелёных проверок**

После успешного выполнения всех команд ниже отметить пункт 15 как ✅ в `ROADMAP.md` и добавить запись в `CHANGELOG.md` в раздел невыпущенных изменений, не меняя номер версии.

- [ ] **Step 3: Выполнить полный набор проверок**

Run:

```sh
git diff --check
cargo fmt --check
cargo test --locked
cargo clippy --locked --all-targets -- -D warnings
cargo audit
sh packaging/verify-version.sh
sh packaging/test-release-scripts.sh
sh packaging/verify-source-archive.sh
```

Expected: все команды завершаются с кодом 0; версия `0.3.3` остаётся неизменной; изменения не закоммичены.

