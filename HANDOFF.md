# HANDOFF — текущая задача

> Решения — `architecture/decisions.md`, планы — `status/`.

## Задача

**[В4, сечения и совмещение с видом](status/ESKD/views.md).** В `feat/eskd-v4-sections` реализованы `SectionKind` (`Full`, `Removed`, `Superimposed`, `HalfView`), `HalfSectionSide`, поворот `rotation_deg` с символом `↺`, ГОСТ 2.305 п. 7.9/7.10, `HalfView` (проверка симметрии, волнистая граница при ребре на оси по п. 6.14, обрезка штриховки и осевых), `DiameterStyle::Broken` на цилиндрах разрезов и половин видов (ГОСТ 2.307 п. 5.18а), UI выбора режима в `mcadr-view`. Рендеры: `render/eskd.m8vOmVgS/v4-sections-1.png`, `render/eskd.50v520Vy/v4-half-view-1.png`.

**[В3, рис. 61](status/ESKD/views.md), D494.** Принято автором по PDF `render/eskd.YSUL8qry/flange-61-section-1.png` (`41ec2f7`).

**[Настройка размеров и выносок](status/ESKD/dimension-tuning.md), D493.** Влито (`b987386`).

**[В2](status/ESKD/views.md), D492.** Влито: обозначение разреза по ГОСТ 2.305-2008, п. 6.7 (`symmetric_about_z`), `section.letter`, `rename_section`, `SectionMarkStyle` в СТП.

**[В1.5 §5](status/drawing-documents.md), D485–D487.** Вынос вверх, параллельные проекции и кэш контуров. Замеры Criterion в плане. В Windows проверить перенос за верхней кромкой и D483–D484 на копии drawing.mdw с test25.json.

**В1.5 §4, D482.** 51f10b6 — [перенос на копии](architecture/commands.md#перенос-встроенных-листов-d482) через CLI и MCP. PDF книги совпал после переноса папки. Листы с правками в levels не поддержаны. Запись встроенных листов сохраняем до приёмки автором.

**В1.5 §3, D479–D481.** [Связанный эскиз](architecture/commands.md#связанный-вид-эскиза-d481) ждёт ручной приёмки в Windows. Состав сборки отложен до этапа сборок.

**[Типовые центры видов](status/ESKD/views.md), D456.** Реализованы схемы А4–А0 в СТП, создание и смена формата с переносом размеров. Ручная доводка сохраняется до смены формата или ориентации. Тесты в drawing/standard.rs, проверка scripts/check.sh. Осталась ручная приёмка в Windows.

**[В1.5](status/drawing-documents.md), D452–D466.** `DrawingDocument`/`DrawingSession` в datum-model; Ctrl+O и drop *.drawing.json открывают холст рядом с 3D. Изоляция тела (D461), несохранённые правки и подсветка рёбер (D462–D463), «Указать файл…» (D464), канавка и тор (D465–D466 — приняты в Windows). Для встроенных листов остаётся `export_pdf`.

**[Поля масштаба и формата](status/drawing-panel-scale-format.md), D450, D476.** При смене масштаба каждый вид сохраняет свой центр на листе. Проверить на test24 переход 1:1 → 1:4 → 1:1 и отмену.

**[Несимметричные фаски](status/asymmetric-chamfer.md), D420–D425.** Эскиз и тело приняты в Windows, #344. Просвет стрелок D426 принят, порог 6 мм. Осталась ручная сверка пресетов и предпросмотра в Windows.

**[ЕСКД, этап 3](status/ESKD/03-groups.md), D427–D449.** Принято по PDF v3; [тексты и таблицы](status/ESKD/text-and-tables.md) закрыты, [СТП](status/ESKD/settings.md) принята. **Новые параметры правил сразу добавлять в настройки СТП** ([план](status/ESKD/README.md)). [Виды](status/ESKD/views.md): В0–В2 выполнены (D451, D488–D492). Виды, опоры и удаление — `placement.rs`, `deletion.rs`, `dimensions.rs`, `session.rs`. Гиб 60°, угол 120° сверить на этапе 5. Сокращение лишних действий в редакторе видов — отдельная работа.

**Отбортовки (D352–D373).** Влиты (PR #317, #320). Осталась приёмка зеркал и посадочных размеров в Windows, включая `test26.json`. [План](status/path-flange.md).

**Гиб по линии и отбортовка (D312, D334–D336).** `E` выбирает линию эскиза/кромку, `test12`/`test13` проверены в Windows `a20a143`, дальше ревью PR. [План](status/bend-by-line.md).

**Штампы (D313–D332).** Семейства, жалюзи, торовый переход, пуклёвки реализованы; далее — ручная приёмка и ревью PR. [План](status/stamp-component.md).

**Windows 7 (D374).** Работает на Win7 (таргет `x86_64-win7-windows-msvc`, бэкенд `VULKAN|GL`); Win7-сборка и архив — только в `release.yml`. Осталась приёмка GT 710 и релиз. [План](status/win7-support.md).

**Редактор уроков (D333, пауза).** При возобновлении — сбой «Дойти до шага». [План](status/lesson-editor.md).

**Метаданные (D308–D310).** F12 покрывает эскиз и дерево; далее — штампы, тела, рёбра и грани.

Пилот v2.3: 3 задачи приняты (`status/journal.jsonl`). [Разбиение архитектуры](status/architecture-split.md). Модели: `C:\develop\datum-test\Детали\`.

**Windows CI.** #310/#312 — разброс CPU раннера; Linux 5:16 → 3:15, Windows 4:18. [Замеры](status/windows-ci.md).

## Следующий шаг

- Ручная приёмка В4 по PDF и UX редактора чертежа (удаление видов по `Del` на самостоятельных листах, разделение создания/свойств); далее по видам — В5–В8 ([план](status/ESKD/views.md)).
- Массив и зеркало: осталась ручная приёмка (`test17.json`). [План](status/mirror-flange-group.md).
- Массив листа (D339–D341): дальше — ветвящиеся развёртки и перенос узлов. [План](status/part-feature-pattern.md).
- Осталась ручная приёмка «Кромки». [План](status/part-feature-selection.md). Уточнить приёмку `test11.json` (фланец до грани, [план](status/flange-to-face-side.md)).
- Подключить настройки стороны штамповки и способа реза эскиза к операции штамповки; второй режим D289 — рез самим штампом.
- Расширить F12 и команды метаданных на тела, рёбра и грани; определить устойчивые ссылки и поведение при потере ссылки.
- Отложено: рост длительности Linux CI, `ROADMAP.md`; в пилоте аргумент за профили проверок.

## Проверки

- В1.5 §2.2 — scripts/check.sh с OCP, win-build e6a6471, scripts/check-drawing.py прошли. Для datum-demo нужны «Лист 2 мм» и «Ролик R6». В model4 и test3 проверить вырез через гиб и потерю грани.
- В2 (D451), D374 (`--win7`), D450 — `scripts/check.sh` зелёный, хеши совпали.

## Не трогать

Untracked файлы автора: `crates/datum-ops/tests/stamp_spike.rs`, `examples/stamp-leaf.json`. Кэш `status/summary.md` исключён из Git.
