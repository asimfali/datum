# HANDOFF — текущая задача

> Решения — `architecture/decisions.md`, планы — `status/`.

## Задача

**[Типовые центры видов](status/ESKD/views.md), D456.** Реализованы схемы А4–А0 в СТП, создание и смена формата с переносом размеров. Ручная доводка сохраняется до смены формата или ориентации. Тесты в drawing/standard.rs, проверка scripts/check.sh. Осталась ручная приёмка в Windows.

**[В1.5](status/drawing-documents.md), D452–D455.** #364 и #365 влиты, D464–D466 в `fix/drawing-links-and-torus`. D455–D460 — `DrawingDocument` в `datum-model/src/drawing/document.rs`, источники видов, несколько исполнений и документов в PDF, частичный предпросмотр и кэш. Пример tests/drawings/variants/example.drawing.json. В datum-view Ctrl+O и перетаскивание *.drawing.json открывают холст рядом с 3D. D461 — временная изоляция тела в исполнении вида, Esc восстанавливает показ модели. ViewTarget в datum-model/src/drawing.rs. Тесты drawing_isolation, clicking_a_view, scripts/check.sh. D462 — открытие и «Обновить чертёж» учитывают несохранённые правки открытых моделей, после закрытия обновление читает диск. Тест drawing_source_includes_pending_edits. D463 — щелчок по ребру проекции подсвечивает его на виде и в изоляции 3D. Проверки orthographic, clicking_a_view, drawing_isolation. D464 — восстановление ссылок видов через «Указать файл…» в datum-view/src/drawing.rs, тест standalone_relink, scripts/check.sh. D464 принято в Windows. D465 — канавка втулки, datum-brep/src/orthographic.rs, тесты projects_the_ в datum-model, scripts/check.sh. Принято в Windows. D466 — 3D-силуэт втулки, tess.rs, scene.rs, render.rs. Тест a_rotating_bush, scripts/check.sh. Поворот принят в Windows. Сборки ждут модели вхождений. MCP использует встроенные листы.

**Поля масштаба и формата в общей панели ([план](status/drawing-panel-scale-format.md), D450).** Влито: [PR #362](https://github.com/asimfali/datum/pull/362), `5832a73`, принято автором в Windows. В верхней панели после «Тела»: «Масштаб» (`Авто` + ряд ГОСТ 2.302-68, `DRAWING_SCALES` в `datum-model`) задаёт масштаб новых видов и правит выделенный вид с потомками; «Формат» A4…A0 + ориентация (кнопки, клавиши `v`/`h`) через команду `update_sheet_format`, листы цепочки смещаются; без листов чертежа контролы неактивны. Правка масштаба выделенного вида — при открытом инструменте «Виды». Кратные форматы и произвольные масштабы не входят.

**[Несимметричные фаски](status/asymmetric-chamfer.md), D420–D425.** Эскиз и тело приняты в Windows, #344. Просвет стрелок D426 принят, порог 6 мм. Осталась ручная сверка пресетов и предпросмотра в Windows.

**[ЕСКД, этап 3](status/ESKD/03-groups.md), D427–D449.** Принято по PDF v3; [тексты и таблицы](status/ESKD/text-and-tables.md) закрыты, [СТП](status/ESKD/settings.md) принята. **Новые параметры правил сразу добавлять в настройки СТП** ([план](status/ESKD/README.md)). [Виды](status/ESKD/views.md): В0 и В1 приняты автором в Windows. Виды, опоры и удаление — `placement.rs`, `deletion.rs`, `dimensions.rs`, `session.rs`. В2 начат в `feat/flange-section` от #362. D451 — контуры фланца в `datum-brep/src/section.rs`, тест `flange_section_xy` в `datum-model/src/drawing.rs`. Гиб 60°, угол 120° сверить на этапе 5. Сокращение лишних действий в редакторе видов — отдельная работа.

**Отбортовки (D352–D373).** Влиты (PR #317, #320). Осталась приёмка зеркал и посадочных размеров в Windows, включая `test26.json`. [План](status/path-flange.md).

**Гиб по линии и отбортовка (D312, D334–D336).** `E` выбирает линию эскиза/кромку, `test12`/`test13` проверены в Windows `a20a143`, дальше ревью PR. [План](status/bend-by-line.md).

**Штампы (D313–D332).** Семейства, жалюзи, торовый переход, пуклёвки реализованы; далее — ручная приёмка и ревью PR. [План](status/stamp-component.md).

**Windows 7 (D374, пауза).** Tier 3 с `build-std`; Vulkan/GL на Kepler 474.89. [План](status/win7-support.md).

**Редактор уроков (D333, пауза).** При возобновлении — сбой «Дойти до шага». [План](status/lesson-editor.md).

**Метаданные (D308–D310).** F12 покрывает эскиз и дерево; далее — штампы, тела, рёбра и грани.

Пилот v2.3: 3 задачи приняты (`status/journal.jsonl`). [Разбиение архитектуры](status/architecture-split.md). Модели: `C:\develop\datum-test\Детали\`.

**Windows CI.** Скачок #310/#312 — разброс CPU раннера; Linux 5:16 → 3:15, Windows 4:18. [Замеры](status/windows-ci.md).

## Следующий шаг

- В1.5 — выделить состояние чертежа для записи и опоры видов, затем деревья и фрагменты. После этого В2 — реализовать зависимый вид с опорами следа по D451, видимость за плоскостью, затем штриховку и размещение. Пока доступна только геометрия сечения в ядре.
- Массив и зеркало: осталась ручная приёмка (`test17.json`). [План](status/mirror-flange-group.md).
- Массив листа (D339–D341): дальше — ветвящиеся развёртки и перенос узлов. [План](status/part-feature-pattern.md).
- Осталась ручная приёмка «Кромки». [План](status/part-feature-selection.md). Уточнить приёмку `test11.json` (фланец до грани, [план](status/flange-to-face-side.md)).
- Подключить настройки стороны штамповки и способа реза эскиза к операции штамповки; второй режим D289 — рез самим штампом.
- Расширить F12 и команды метаданных на тела, рёбра и грани; определить устойчивые ссылки и поведение при потере ссылки.
- Отложено: рост длительности Linux CI, `ROADMAP.md`; в пилоте аргумент за профили проверок.

## Проверки

- В1.5 — три теста `drawing::document` и выпуск общей PDF-книги из двух примеров прошли.

- В2, D451 — `scripts/check.sh` прошёл после пересборки тестов datum-sketch со старым путём к шрифтам. Сравнение сечений `render/flange-section-b2.svg` совпало на 1/4/16 потоках.

- D450: `CI=true scripts/check.sh` зелёный (27 тест-бинарей, детерминизм, OCP).
- D396–D415: `CI=true scripts/check.sh` ок; приёмка размеров и осевых в Windows.

## Не трогать

Untracked файлы автора: `crates/datum-ops/tests/stamp_spike.rs`, `examples/stamp-leaf.json`. Кэш `status/summary.md` исключён из Git.
