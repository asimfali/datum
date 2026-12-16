# HANDOFF — текущая задача

> Решения — `architecture/decisions.md`, планы — `status/`.

## Задача

**[В1.5 §2.1](status/drawing-documents.md#21-виды-и-размеры), D467–D473.** После дерева листов (#371) подключены «Виды» и «Размеры» на самостоятельном чертеже. Шесть значков, временные параметры, выбор файла, исполнения, тела и направления с куба, привязка проекции к родителю. В datum-model — drawing.rs и drawing/document.rs, в datum-view — app.rs, drawing.rs, drawing/{creation,placement,dimensions}.rs и ru.ftl. Проверки — standalone_views, standalone_commands, standalone_dimension и scripts/check.sh. Приёмка Windows (f189370) не пройдена: неверные опоры и размер на втулке. Проекция: курсор по ЕСКД без подмены, без наложений, по экземпляру; стрелки — вид на зазоре СТП view_gap_mm; мышь: вид, Shift по оси, Ctrl группа, подпись в листе; тесты standalone_views_*. D472 — выбор рёбер втулки, длина, расстояние и угол, предпросмотр и Esc. Файлы orthographic.rs, drawing/dimensions.rs в модели и окне. После размещения команда размеров остаётся активной до Esc или смены инструмента, отмена по одному размеру. Тесты window_two_dimensions, window_ и aligned_edge_distance. D473 — выбор открытой модели (app.rs, drawing/creation.rs, standalone_views). Далее направление по грани или плоскости и приёмка §2.1 в Windows. После оформления — умный размер одной кнопкой (status/ESKD/README.md). §2.2 отложен. Старые inputs — перенос.

**[Типовые центры видов](status/ESKD/views.md), D456.** Реализованы схемы А4–А0 в СТП, создание и смена формата с переносом размеров. Ручная доводка сохраняется до смены формата или ориентации. Тесты в drawing/standard.rs, проверка scripts/check.sh. Осталась ручная приёмка в Windows.

**[В1.5](status/drawing-documents.md), D452–D466.** `DrawingDocument` и `DrawingSession` в datum-model, пример tests/drawings/variants/example.drawing.json; Ctrl+O и перетаскивание *.drawing.json открывают холст рядом с 3D. D461 — изоляция тела в исполнении вида, Esc восстанавливает показ. D462–D463 — открытие и «Обновить чертёж» берут несохранённые правки, выбор ребра подсвечивает его на виде и в 3D. D464 — «Указать файл…», тест standalone_relink. D465–D466 — канавка втулки и силуэт тора; тесты projects_the_, a_rotating_bush. D464–D466 приняты в Windows. MCP использует встроенные листы.

**[Поля масштаба и формата](status/drawing-panel-scale-format.md), D450.** Влито #362 (`5832a73`), принято в Windows. «Масштаб», «Формат» и ориентация — в верхней панели; правка масштаба выделенного вида — при открытом инструменте «Виды».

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

- В1.5 — фрагменты (D453), общие команды открытия, правки, сохранения и PDF из окна, CLI и MCP, затем В2 (разрез, видимость, штриховка).
- Массив и зеркало: осталась ручная приёмка (`test17.json`). [План](status/mirror-flange-group.md).
- Массив листа (D339–D341): дальше — ветвящиеся развёртки и перенос узлов. [План](status/part-feature-pattern.md).
- Осталась ручная приёмка «Кромки». [План](status/part-feature-selection.md). Уточнить приёмку `test11.json` (фланец до грани, [план](status/flange-to-face-side.md)).
- Подключить настройки стороны штамповки и способа реза эскиза к операции штамповки; второй режим D289 — рез самим штампом.
- Расширить F12 и команды метаданных на тела, рёбра и грани; определить устойчивые ссылки и поведение при потере ссылки.
- Отложено: рост длительности Linux CI, `ROADMAP.md`; в пилоте аргумент за профили проверок.

## Проверки

- В1.5 §2.1 — standalone_views и check.sh зелёные; Windows за автором.

- В1.5 — три теста `drawing::document` и выпуск общей PDF-книги из двух примеров прошли.

- В2, D451 — `scripts/check.sh` прошёл после пересборки тестов datum-sketch со старым путём к шрифтам. Сравнение сечений `render/flange-section-b2.svg` совпало на 1/4/16 потоках.

- D374: check.sh зелёный; `--win7` собран, хеши сошлись.
- D450, D396–D415: `CI=true scripts/check.sh` зелёный; приёмка размеров и осевых в Windows.

## Не трогать

Untracked файлы автора: `crates/datum-ops/tests/stamp_spike.rs`, `examples/stamp-leaf.json`. Кэш `status/summary.md` исключён из Git.
