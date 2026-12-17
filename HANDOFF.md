# HANDOFF — текущая задача

> Решения — `architecture/decisions.md`, планы — `status/`.

## Задача

**[Ребрендинг MCADR, этап 1](architecture/decisions.md), D477.** Переписаны `README.md` и `README.ru.md` под бренд **MCADR** (*Multi-Core CAD in Rust*) с честным сравнением CAD (дополняет D136). Добавлены 3 демонстрационные листовые детали (`examples/showcase_{housing,louvers,ribs}.json`), 2 двухлистовых чертежа ЕСКД (`examples/showcase_{ru,en}.drawing.json`) и 5 скриншотов в `docs/images/`. Следующий этап — переименование крейтов (`datum-*` → `mcadr-*`), бинарника и CI отдельным PR.

[DeepSeek](DEEPSEEK.md) — обмен через `ab-datum` дома проверен из Codex и Antigravity (`agy`). Повторить на работе.

**[В1.5 §2.2](status/drawing-documents.md#22-общие-команды-и-выпуск).** Автор принял §2.1 (D467–D474). D475 — команда `drawing` для CLI и MCP, общие с окном правки листов и выпуск PDF. См. [пример](architecture/commands.md#самостоятельный-чертёж-d475), datum-model/src/drawing/command.rs и datum-view/src/app.rs.

**[Типовые центры видов](status/ESKD/views.md), D456.** Реализованы схемы А4–А0 в СТП, создание и смена формата с переносом размеров. Ручная доводка сохраняется до смены формата или ориентации. Тесты в drawing/standard.rs, проверка scripts/check.sh. Осталась ручная приёмка в Windows.

**[В1.5](status/drawing-documents.md), D452–D466.** `DrawingDocument` и `DrawingSession` в datum-model, пример tests/drawings/variants/example.drawing.json; Ctrl+O и перетаскивание *.drawing.json открывают холст рядом с 3D. D461 — изоляция тела в исполнении вида, Esc восстанавливает показ. D462–D463 — открытие и «Обновить чертёж» берут несохранённые правки, выбор ребра подсвечивает его на виде и в 3D. D464 — «Указать файл…», тест standalone_relink. D465–D466 — канавка втулки и силуэт тора; тесты projects_the_, a_rotating_bush. D464–D466 приняты в Windows. Для встроенных листов остаётся `export_pdf`.

**[Поля масштаба и формата](status/drawing-panel-scale-format.md), D450, D476.** При смене масштаба каждый вид сохраняет свой центр на листе. Проверить на test24 переход 1:1 → 1:4 → 1:1 и отмену.

**[Несимметричные фаски](status/asymmetric-chamfer.md), D420–D425.** Эскиз и тело приняты в Windows, #344. Просвет стрелок D426 принят, порог 6 мм. Осталась ручная сверка пресетов и предпросмотра в Windows.

**[ЕСКД, этап 3](status/ESKD/03-groups.md), D427–D449.** Принято по PDF v3; [тексты и таблицы](status/ESKD/text-and-tables.md) закрыты, [СТП](status/ESKD/settings.md) принята. **Новые параметры правил сразу добавлять в настройки СТП** ([план](status/ESKD/README.md)). [Виды](status/ESKD/views.md): В0 и В1 приняты автором в Windows. Виды, опоры и удаление — `placement.rs`, `deletion.rs`, `dimensions.rs`, `session.rs`. В2 начат в `feat/flange-section` от #362. D451 — контуры фланца в `datum-brep/src/section.rs`, тест `flange_section_xy` в `datum-model/src/drawing.rs`. Гиб 60°, угол 120° сверить на этапе 5. Сокращение лишних действий в редакторе видов — отдельная работа.

**Отбортовки (D352–D373).** Влиты (PR #317, #320). Осталась приёмка зеркал и посадочных размеров в Windows, включая `test26.json`. [План](status/path-flange.md).

**Гиб по линии и отбортовка (D312, D334–D336).** `E` выбирает линию эскиза/кромку, `test12`/`test13` проверены в Windows `a20a143`, дальше ревью PR. [План](status/bend-by-line.md).

**Штампы (D313–D332).** Семейства, жалюзи, торовый переход, пуклёвки реализованы; далее — ручная приёмка и ревью PR. [План](status/stamp-component.md).

**Windows 7 (D374).** Работает на Win7 (таргет `x86_64-win7-windows-msvc`, бэкенд `VULKAN|GL`); Win7-сборка и архив — только в `release.yml`. Осталась приёмка GT 710 и релиз. [План](status/win7-support.md).

**Редактор уроков (D333, пауза).** При возобновлении — сбой «Дойти до шага». [План](status/lesson-editor.md).

**Метаданные (D308–D310).** F12 покрывает эскиз и дерево; далее — штампы, тела, рёбра и грани.

Пилот v2.3: 3 задачи приняты (`status/journal.jsonl`). [Разбиение архитектуры](status/architecture-split.md). Модели: `C:\develop\datum-test\Детали\`.

**Windows CI.** #310/#312 — разброс CPU раннера; Linux 5:16 → 3:15, Windows 4:18. [Замеры](status/windows-ci.md).

## Следующий шаг

- В1.5 §3 — источники видов и фрагменты (D453), затем перенос листов и В2 (разрез, видимость, штриховка).
- Массив и зеркало: осталась ручная приёмка (`test17.json`). [План](status/mirror-flange-group.md).
- Массив листа (D339–D341): дальше — ветвящиеся развёртки и перенос узлов. [План](status/part-feature-pattern.md).
- Осталась ручная приёмка «Кромки». [План](status/part-feature-selection.md). Уточнить приёмку `test11.json` (фланец до грани, [план](status/flange-to-face-side.md)).
- Подключить настройки стороны штамповки и способа реза эскиза к операции штамповки; второй режим D289 — рез самим штампом.
- Расширить F12 и команды метаданных на тела, рёбра и грани; определить устойчивые ссылки и поведение при потере ссылки.
- Отложено: рост длительности Linux CI, `ROADMAP.md`; в пилоте аргумент за профили проверок.

## Проверки

- В1.5 §2.2 — scripts/check.sh с OCP, win-build e6a6471, scripts/check-drawing.py в Linux и Windows прошли. Для datum-demo нужны «Лист 2 мм» и «Ролик R6». После сборки scripts/win-build.sh добавляет недостающие материалы, правила и инструменты рядом с exe. В model4 и test3 отдельно проверить вырез через гиб и потерю грани.

- В1.5 — три теста `drawing::document` и выпуск общей PDF-книги из двух примеров прошли.

- В2, D451 — `scripts/check.sh` прошёл после пересборки тестов datum-sketch со старым путём к шрифтам. Сравнение сечений `render/flange-section-b2.svg` совпало на 1/4/16 потоках.

- D374: check.sh зелёный; `--win7` собран, хеши сошлись.
- D450, D396–D415: `CI=true scripts/check.sh` зелёный; приёмка размеров и осевых в Windows.

## Не трогать

Untracked файлы автора: `crates/datum-ops/tests/stamp_spike.rs`, `examples/stamp-leaf.json`. Кэш `status/summary.md` исключён из Git.
