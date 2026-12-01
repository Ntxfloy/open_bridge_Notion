# Проверка ветки 2.1.0rc2

## 1. Быстро и без КОМПАСа

Из корня ветки: `python demo_resume.py`. Нужен только Python 3.10+. Временный проект должен показать `unverified`, затем `recorded_pass` в новом процессе, единственный вызов `Meter.value` (без `Other.value`) и `stale` после правки. Демо не открывает туннель и не читает ваш рабочий конфиг.

## 2. Два чата и два изображения

Подготовьте отдельные папки с копиями: рабочую и эталонную. Пример фрагмента конфигурации:

```json
{
  "workspaces": {"work": "C:\\BridgeTest\\work", "reference": "C:\\BridgeTest\\baseline"},
  "default_workspace": "work",
  "readonly_workspaces": ["reference"],
  "mode": "developer",
  "tunnel_mode": "none",
  "kompas_live": false
}
```

После перезапуска `get_status` показывает `2.1.0rc2` и список `READ-ONLY REFERENCE`. Для теста не используйте рабочие `NB_CONFIG_FILE`/`NB_STATE_DIR` другой установки.

1. После правки рабочего файла **до проверки**: `save_checkpoint(item="sheet1", goal="Сверить выноску", next_step="Сравнить верхний правый угол", files=["sheet1.cdw"])`. Сохраните `revision`.
2. `record_check(item="sheet1", revision=1, kind="visual", before="@reference/before.png", view="лист 1, угол, 1:2")` оставит `unverified`. Для следующей записи возьмите новую ревизию из ответа.
3. Посмотрите два разных оттиска одного места в одном масштабе. В `record_check` передайте оба пути (`before` и `after="after.png"`), название вида и `reviewed=true`. Разные размеры снимков отклоняются. Программа не выдаёт проверку геометрии только за совпадение пиксельных размеров.
4. В новом чате попросите «Продолжай работу в @work». `resume_work(project="@work", item="sheet1")` вернёт цель, следующий шаг, состояние и версии файлов. Измените один снимок в тестовой папке и повторите: ожидается `stale`. При недоступности файла или превышении бюджета вместо ложного успеха будет `unverified`.

Для кода замените визуальный шаг на `record_check(kind="test", command_label="python -m unittest", exit_code=0, log="tests.log", diff="changes.diff", ...)`. Результат **сообщённый**, а не самостоятельно вычисленный мостом: сначала действительно запустите тест. Лог и diff должны быть разными файлами. Смена версии входов требует новой контрольной точки.

До 12 входных файлов на одну задачу, 64 МиБ на файл и 192 МиБ чтения на запрос. У большой очереди есть `limit`, `offset`, `next_offset`. Для поиска ссылок задайте файл определения и квалифицированное имя. При несовпадающих корнях импорта задайте `scan_root`; проверяйте `partial_scan`, `skipped`, `results_truncated`, `unresolved_same_spelling`.

## 3. Ручная приёмка КОМПАС-3D на Windows

Используйте автономные копии CDW/SPW. Операции не переносят внешние зависимости составных документов. Для живых вызовов включите `kompas_live`, запустите КОМПАС и проверьте `kompas_status`. Перед первой записью:

```text
kompas_api_search(query="IRoughParams.ShelfDirection", api="API7", k=6)
kompas_enum_values(name="ksShelfDirectionEnum")
kompas_document_info(path="@work/sample.cdw", offset=0, limit=5)
kompas_export(path="@work/sample.cdw", output_path="@work/output/before.pdf", format="pdf")
```

Для правки CDW возьмите **фактические** `view_number`, `reference` и старый текст из ответа, а не из чужого чертежа. Для SPW нужны `description`, индекс объекта и тип колонки; многострочную ячейку адаптер менять не будет. Сначала `kompas_edit_copy(..., dry_run=true)`. Дальше передайте `dry_run=false`, полученный `expected_sha256` и **ещё не существующий** `output_path` с тем же расширением. При успехе должны быть `reopened=true`, нужное `observed` и SHA-256 результата; входной SHA не изменяется. Сравните свежие оттиски и отдельно запишите визуальную проверку. Операции сериализованы: занятая сессия отклоняет параллельный запрос.

## 4. Тесты для разработчиков

```powershell
python -m pip install -r requirements.txt
python -m unittest discover -s tests -v
python -m unittest discover -s integration -v
```

Модульные проверки используют временные файлы; тесты COM работают с заменой приложения. Протокольный тест использует настоящий SDK внутри процесса, без публичного порта. Для отдельного теста реальной сборки TeX установите `latexmk` и `pdflatex` и задайте `$env:BRIDGE_TEST_REAL_TEX='1'`. Успех тестового адаптера не означает, что проведён запуск на конкретной сборке Windows/КОМПАСа.
