# HANDOFF — текущая задача

> Решения — `architecture/decisions.md`, планы — `status/`.

**Массив листа и зеркало (D346–D351, D370–D371).** Влито в #319. [Группы и гиб](status/sheet-feature-groups.md), [массивы](status/part-feature-pattern.md).

## Задача

**[Несимметричные фаски](status/asymmetric-chamfer.md), D420–D425.** Эскиз и тело приняты в Windows, #344. Правка, отмена и повтор проверены в `fillet.rs`. Просвет стрелок D426 принят автором, порог 6 мм. Рис. 58 проверен в `drawing.rs` на `asymmetric-chamfer.json`, достаточно обычных размеров. Острый угол проверен при обоих обходах эскиза. Осталась ручная сверка пресетов и предпросмотра в Windows. `scripts/check.sh` прошёл без OCP. Для тестов шрифтов `target/debug/deps/fonts → ../../../fonts`.

**[ЕСКД, этап 3](status/ESKD/03-groups.md), D427–D429.** Принято по PDF v3. [Тексты и таблицы](status/ESKD/text-and-tables.md) закрыты (D431–D432). D435 влит (PR #351). [СТП](status/ESKD/settings.md) D433–D434, D436–D438: все 8 пунктов приняты автором (`drawing_settings.rs`, `pdf.rs`). **Новые параметры правил сразу добавлять в настройки СТП** ([план](status/ESKD/README.md)). Проверки без OCP. D440–444 влиты (#357, #358), сетка и круг приняты. [Виды](status/ESKD/views.md). В0 принят. В1 D445–D449 на проверке. По замечанию автора добавлены куб, базовые и рабочие плоскости (`orthographic.rs`, `drawing.rs`, `app.rs`). Виды, опоры и удаление — `placement.rs`, `deletion.rs`, `dimensions.rs`, `session.rs`. `scripts/check.sh` без OCP. Далее В2 — осевой разрез фланца. Гиб 60°, угол 120° сверить на этапе 5.

**[Чертежи](status/drawing.md)** влиты (#334, #335).

**Текст в эскизе и DXF (D382).** Влит (PR #333). [План](status/sketch-text.md).

**Отбортовки (D352–D373).** Влиты через PR #317 и #320 (`6aafb40`). Выпущен `v0.5.7` (`1756bc8`, PR #318). Осталась приёмка зеркал и посадочных размеров в Windows, включая `test26.json`. [План](status/path-flange.md).

**Windows 7 (D374, пауза).** Tier 3 с `build-std`; Vulkan/GL на Kepler 474.89. [План](status/win7-support.md), PR #321.

**Редактор настроек (D376–D377).** PR #324/#325 влиты. Восстановление развёрнутого окна принято в Windows. [План](status/settings-editor.md).

**Гиб по линии и отбортовка (D312, D334–D336).** `E` выбирает линию эскиза/кромку, `test12`/`test13` проверены в Windows `a20a143`, дальше ревью PR. [План](status/bend-by-line.md).

**Редактор уроков (D333, пауза).** Иерархия `lessons/<lang>/`, запись шагов; при возобновлении — сбой «Дойти до шага». [План](status/lesson-editor.md).

**Штампы (D313–D332).** Семейства, правка листа со штампами (`Детали/stamp.json`), жалюзи, торовый переход (`stamp-torus.json`), пуклёвки и общий лист `examples/stamps.json` реализованы; далее — ручная приёмка и ревью PR. [План](status/stamp-component.md).

**Фланец до грани (D311).** Влит в PR #297 (`aa22d8b`); уточнить приёмку `test11.json`. [План](status/flange-to-face-side.md).

**Метаданные (D308–D310).** F12 и команды покрывают эскиз и дерево; далее — штампы, тела, рёбра и грани.

Пилот v2.3: 3 задачи приняты (`status/journal.jsonl`). [Разбиение архитектуры](status/architecture-split.md). Модели: `C:\develop\datum-test\Детали\`.

**Windows CI.** Скачок #310/#312 — разброс CPU раннера. После объединения тестов и правки профиля Linux 5:16 → 3:15, Windows 4:18. [Замеры](status/windows-ci.md).

## Следующий шаг

- Чертежи (D392): автосжатие, силуэт втулки и стыки рамки проверены. Развёртка принята в Windows (`4ae0615`). Пример А4 и атлас спецсимволов в `datum-demo/Чертежи`. [План](status/drawing.md).

- Массив и зеркало: правка образцов, смена плоскости зеркала, зеркало на `test17.json` — реализованы; осталась ручная приёмка. [План](status/mirror-flange-group.md).

- Массив листа (D339–D341): `test14/15/16` строятся, Windows `114cbf2`. Дальше — ветвящиеся развёртки и перенос узлов. [План](status/part-feature-pattern.md).
- Выбор и зеркало приняты на `test13/14`. Осталась ручная приёмка «Кромки». [План](status/part-feature-selection.md).

- Постановка штампа и семейства приняты (0.5.6, `33cec459`), PR #305. [План](status/stamp-component.md).

- Подключить настройки стороны штамповки и способа реза эскиза к операции штамповки.
- Продолжить расширение F12 и команд метаданных на тела, рёбра и грани. Для этих объектов определить устойчивые ссылки и поведение при потере ссылки после перестроения.

- Второй режим D289 — рез самим штампом.
- Отложено: рост длительности Linux CI (3 мин → 5:06), `ROADMAP.md`; в пилоте зафиксирован аргумент за профили проверок (216 с код против 56 с docs).

## Проверки

- D413–D415: `scripts/check.sh` ок. Проверены рамка/штампы, сфера (`○R`, `Сфера ⌀`), группировка цилиндров, `□30`, `60×40`/`40×60`. [Эталон](/tmp/datum-eskd-sphere-square-rect.pdf), [Радиусы](/tmp/datum-eskd-radius-special.pdf), [Диаметры](/tmp/datum-eskd-diameter.pdf).
- D407–D412: `scripts/check.sh` ок. Радиусы (включая `R0,5`, общую полку, полку 45°), диаметры, длина дуги (включая `/tmp/datum-eskd-arc-length.pdf`).
- D396–D404: `CI=true scripts/check.sh` ок. Осевые, шрифт Type B (`/tmp/datum-eskd-centerlines.pdf`, `/tmp/datum-eskd-type-b.pdf`); Windows `b3d8c28`.
- Карман, паз, батчи: `CI=true scripts/check.sh` ок (`status/journal.jsonl`).

## Не трогать

Untracked файлы автора: `crates/datum-ops/tests/stamp_spike.rs`, `examples/stamp-leaf.json`. Кэш `status/summary.md` исключён из Git.
