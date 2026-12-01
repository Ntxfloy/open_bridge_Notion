# Open Notion Bridge (Rust Native)

Самостоятельный нативный MCP-мост для Windows x64 на Rust (`~5 МБ`, без встроенного Python). Объединяет файловые операции, атомарные патчи с откатом, Git, разбор документов (DOCX/XLSX/PPTX/PDF), индексацию Python через tree-sitter, контрольные точки, локальную веб-панель управления, постоянный VPS-туннель, свободный терминал (`allow_shell`) и нативную интеграцию КОМПАС-3D через Windows COM.

Предыдущая реализация на Python 2.x сохранена для справки в `legacy/python-v2/`.

## Быстрый запуск на Windows x64

**[Скачать OpenNotionBridge-Rust.exe](windows-x64/OpenNotionBridge-Rust.exe)** · [SHA-256](windows-x64/SHA256SUMS.txt)

```powershell
.\windows-x64\OpenNotionBridge-Rust.exe --self-test
.\windows-x64\OpenNotionBridge-Rust.exe
```

Двойной клик по EXE запускает:
- **Локальную панель управления:** `http://127.0.0.1:8876/`
- **MCP (Streamable HTTP):** `http://127.0.0.1:8877/mcp`
- **Legacy SSE:** `http://127.0.0.1:8877/sse`
- **Stdio-режим:** `--stdio`

При первом запуске создаётся конфиг `%LOCALAPPDATA%\OpenNotionBridge-Rust\bridge-rust.json`, рабочая папка и каталог состояния `.bridge-rust-state`. По умолчанию включён безопасный режим `safe` без публичного туннеля.

## Локальная веб-панель (`http://127.0.0.1:8876/`)

Все изменения применяются на лету без перезапуска EXE и атомарно сохраняются в `bridge-rust.json`:
- **Подключение:** копирование публичного/локального MCP URL, Bearer-токен подгружается только по клику («Показать» или «Копировать»), сброс токена с двухшаговым подтверждением.
- **Туннель:** настройка режимов `vps` (постоянный обратный SSH-туннель на свой VPS с nginx + HTTPS), `external` или `none` и перезапуск туннеля из панели. Пробрасывается только MCP-порт; панель доступна строго с `127.0.0.1`.
- **Рабочие папки:** добавление/удаление каталогов (`@алиас/путь`), выбор основной папки, переключение `RO/RW`. Целый диск (`C:\`) запрещён.
- **Режим доступа и флаги:** `safe` (только чтение), `developer` (правка файлов, патчи, Git, команды), `agent` (+ скриншоты), а также тумблеры `allow_shell`, `kompas_live`, `allow_screen_capture`, `open_dashboard_on_start`.
- **Консоль мониторинга (вкладки):**
  - *Журнал активности* — живой поток вызовов MCP и изменений настроек (таймстамп, статус, аргументы без утечки текстов патчей, задержка в `ms`, поиск, фильтр ошибок, запись в `activity.jsonl`).
  - *Изменения и откат* — список правок с затронутыми файлами и откатом по явному `change_id`.
  - *Процессы* — запущенные мостом фоновые задачи с остановкой.
  - *Инструменты* — каталог активных MCP-команд.
- **Тема:** переключение тёмной и светлой темы (WCAG AA).

## Что входит в сборку (48 MCP-команд)

### Базовые инструменты (42)
- **Файлы и патчи:** `read_file`, `read_multiple_files`, `get_file_info`, `list_directory`, `find_files`, `search_files`, `write_file`, `edit_file`, `edit_lines`, `apply_patch` (с `dry_run` и `expected_preview`), `copy_path`, `move_path`, `delete_path`, `create_directory`, `list_changes`, `undo_change`.
- **Код и документы:** `get_outline`, `find_symbol`, `find_references`, `replace_symbol` (tree-sitter, без запуска Python), `read_document` (DOCX/XLSX/PPTX/PDF с различением страниц без текстового слоя), `latex_build`.
- **Git:** `git_status`, `git_diff` (`stat_only` без подмешивания патча), `git_log`, `git_show`, `git_branch`, `git_add`, `git_commit`, `git_restore`.
- **Контрольные точки и ссылки:** `save_checkpoint`, `record_check`, `resume_work` (проверка SHA-256 источников и доказательств), `get_file_url` (временная ссылка на конкретную версию файла до 24ч), `take_screenshot`.
- **Команды и процессы:** `run_command`, `start_process`, `list_processes`, `read_process_output`, `send_process_input`, `stop_process`.
  - При `allow_shell: false` (по умолчанию) запускаются только именованные рецепты из секции `"recipes"`.
  - При `allow_shell: true` (включается в панели или конфиге) доступны любые команды PowerShell / Python в рабочей папке с контролем таймаута и Windows Job Object.

### Нативная интеграция КОМПАС-3D (6)
Собранный в `windows-x64/OpenNotionBridge-Rust.exe` бинарник включает полный CAD-профиль (`--features kompas`), работающий напрямую через Windows COM `IDispatch` и библиотеки типов API5/API7 без Python и KompasGuard:
- `kompas_status` — проверка установленного КОМПАС-3D и флага `kompas_live`.
- `kompas_api_search`, `kompas_enum_values` — поиск по локальным библиотекам типов API5/API7 и константам.
- `kompas_document_info` — чтение видов, шероховатостей CDW и объектов спецификаций SPW на частной копии.
- `kompas_export` — экспорт CDW/SPW в новый PDF или PNG с проверкой целостности и записью в историю откатов.
- `kompas_edit_copy` — предпросмотр (`dry_run: true`) и правка в новой копии CDW/SPW с проверкой `expected_sha256`, повторным открытием (readback) и откатом:
  - `kind: "roughness"` — правка шероховатости (`view_number`, `reference`).
  - `kind: "spec_cell"` — правка ячейки спецификации SPW (`description`, `row_index`, `column_type`).
  - `kind: "stamp_cell"` — чтение и правка ячейки основной надписи/штампа по `cell_id`.

Для живых операций требуются установленный КОМПАС-3D, режим `developer` или `agent` и `kompas_live: true`.

## Сборка из исходников и тесты

Требуется Rust/Cargo (Windows x64 MSVC). Пользователю готового EXE компилятор не нужен.

```powershell
# Полный прогон тестов (32 теста с модулем КОМПАС)
cargo test --locked --features kompas

# Сборка релизного EXE с КОМПАС, --self-test и упаковкой в windows-x64/
.\build-windows.ps1 -WithKompas -Package

# Сборка облегчённого EXE без CAD (42 команды)
.\build-windows.ps1
```

Отчёт проверок на Windows: [WINDOWS-QA.md](WINDOWS-QA.md).
