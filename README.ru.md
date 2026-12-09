<p align="center"><img src="crates/app/assets/brand/arke.svg" width="96" alt="Логотип Arke"></p>

<h1 align="center">Arke</h1>

<p align="center"><b>Проводник для Windows, который никогда не зависает.</b><br>
Отрисовка на GPU, написан на Rust, один небольшой exe.</p>

<p align="center">
  <a href="https://github.com/Koimsurai/Arke/releases"><img src="https://img.shields.io/github/v/release/Koimsurai/Arke?label=version&color=c2410c" alt="Последний выпуск"></a>
  <a href="https://github.com/Koimsurai/Arke/stargazers"><img src="https://img.shields.io/github/stars/Koimsurai/Arke?style=flat&label=stars&color=c2410c" alt="Звезды на GitHub"></a>
  <img src="https://img.shields.io/badge/Windows-10%20%7C%2011-c2410c" alt="Windows 10 и 11">
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-AGPL--3.0-c2410c" alt="AGPL-3.0"></a>
</p>

<p align="center"><a href="README.md">English</a> · <a href="README.zh-CN.md">简体中文</a> · <a href="README.zh-TW.md">繁體中文</a> · <a href="README.ja.md">日本語</a> · <a href="README.de.md">Deutsch</a> · <a href="README.es.md">Español</a> · <a href="README.pt-BR.md">Português (Brasil)</a> · <b>Русский</b> · <a href="README.fr.md">Français</a> · <a href="README.ko.md">한국어</a></p>

<picture>
  <source media="(prefers-color-scheme: dark)" srcset=".github/assets/hero-dark.webp">
  <img src=".github/assets/hero.webp" alt="Arke показывает папку с областью просмотра и контекстным меню">
</picture>

<div align="center">

### Скачать

| | x64 | ARM64 |
| --- | --- | --- |
| **Установщик** | [arke-setup.exe](https://github.com/Koimsurai/Arke/releases/latest/download/arke-setup.exe) | [arke-arm64-setup.exe](https://github.com/Koimsurai/Arke/releases/latest/download/arke-arm64-setup.exe) |
| **Портативная версия** | [arke.exe](https://github.com/Koimsurai/Arke/releases/latest/download/arke.exe) | [arke-arm64.exe](https://github.com/Koimsurai/Arke/releases/latest/download/arke-arm64.exe) |

[Все релизы](https://github.com/Koimsurai/Arke/releases) · [Scoop](#установка)

</div>

> [!IMPORTANT]
> Arke публикуется только здесь, в [GitHub Releases](https://github.com/Koimsurai/Arke/releases), и в [Scoop bucket](https://github.com/Koimsurai/scoop-bucket), а зеркало находится на [SourceForge](https://sourceforge.net/projects/arke/). Другие сайты для загрузки не мои, и их файлы не совпадают с официальными релизами; `arke-explorer.com` и `github.com/arke-file-explorer` [распространяют вредоносное ПО](https://github.com/Koimsurai/Arke/issues/1034). К каждому релизу приложены контрольные суммы SHA-256 для проверки, а при первом запуске Arke никогда не запрашивает права администратора.

<table align="center">
  <tr>
    <td align="center" width="25%"><h3>0,2 с</h3>20 000 файлов в Корзину<br><sub>Проводник: 47 с</sub></td>
    <td align="center" width="25%"><h3>0,7 с</h3>чтобы открыть папку со 100 000 файлов<br><sub>Проводник: 2–3 с</sub></td>
    <td align="center" width="25%"><h3>10 с</h3>чтобы проиндексировать диск с 4 миллионами файлов<br><sub>Everything: 21 с</sub></td>
    <td align="center" width="25%"><h3>0</h3>телеметрии, учетных записей<br>и рекламы<br><sub>бесплатно, с открытым кодом</sub></td>
  </tr>
</table>

## Почему Arke

- **Он остается отзывчивым.** Построение списка, сортировка, эскизы, поиск и файловые операции
  выполняются вне потока интерфейса. Недоступная сетевая папка или папка со 100 000 файлов не
  мешает прокручивать, печатать и переключать вкладки.
- **Он мгновенно находит что угодно.** Arke ведет индекс имен файлов на ваших локальных дисках,
  актуальный уже в момент открытия.
- **Он создан для работы со многими папками одновременно.** Вкладки на вертикальной боковой панели,
  рабочие области и две панели, которые синхронно перемещаются или сравнивают содержимое.
- **Он бережно относится к вашей системе.** В Windows ничего не меняется, пока вы сами не попросите
  ([что может измениться и как это отменить](docs/system-changes.md), на английском). Расширения
  оболочки других программ работают в отдельном процессе, поэтому ошибка в одном из них не обрушит
  Arke.

Если Arke вам полезен, звезда ⭐ на GitHub поможет другим найти его.

## Возможности

<table>
  <tr>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/layout-editor-dark.webp"><img src=".github/assets/layout-editor.webp" alt="Кнопка «Удалить» перетаскивается с панели инструментов в корзину редактора макета"></picture><br><b>Редактор макета</b><br>Перетаскивайте кнопки панели инструментов и разделы боковой панели прямо в окне, а то, чем не пользуетесь, скрывайте.</td>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/photos-dark.webp"><img src=".github/assets/photos.webp" alt="Прокрутка вида «Фото», рядом месяцы и годы"></picture><br><b>Вид «Фото»</b><br>Изображения в их собственных пропорциях, без обрезки, рядом месяцы и годы.</td>
  </tr>
  <tr>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/split-view-dark.webp"><img src=".github/assets/split-view.webp" alt="Вкладка, разделенная на две панели: слева таблица, справа значки"></picture><br><b>Две панели</b><br>Две панели во вкладке, которые синхронно перемещаются или сравнивают содержимое.</td>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/quick-look-dark.webp"><img src=".github/assets/quick-look.webp" alt="Быстрый просмотр показывает файл Markdown"></picture><br><b>Быстрый просмотр</b><br>Пробел показывает изображения, файлы RAW с камер, PDF, Office, Markdown, код, архивы, видео и аудио.</td>
  </tr>
  <tr>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/context-menu-dark.webp"><img src=".github/assets/context-menu.webp" alt="Контекстное меню Arke"></picture><br><b>Быстрое контекстное меню</b><br>Собственное меню Arke; полное меню Windows — в один щелчок.</td>
    <td width="50%" valign="top"><picture><source media="(prefers-color-scheme: dark)" srcset=".github/assets/themes-dark.webp"><img src=".github/assets/themes.webp" alt="Параметры темы и цвета выделения, светлая и темная"></picture><br><b>Ваши цвета</b><br>Светлая, темная и темно-серая темы, цвета выделения, а также оттенок или изображение фона.</td>
  </tr>
</table>

- **Поиск**: прямо по мере ввода, в папке или на всем компьютере, с фильтрами по типу, размеру и
  дате и поиском внутри файлов ([синтаксис поиска](docs/search.md), на английском).
- **Файлы**: очередь, которую можно приостановить, отмена и повтор действий, пакетное
  переименование и полка для сбора файлов.
- **Расположения**: сетевые папки, которые быстро выдают ошибку, если сервер не в сети, состояние
  OneDrive, телефоны, SFTP и WebDAV (экспериментально), а также архивы zip, 7z, tar и RAR.
- **Windows**: по желанию открывает папки вместо Проводника, а сценарии и лаунчеры могут
  взаимодействовать с ним ([интеграция](docs/integration.md), на английском).
- **Клавиатура и средства чтения с экрана**: все доступно с клавиатуры, любое сочетание клавиш можно
  изменить ([руководство по клавиатуре](docs/keyboard.md), на английском), а со средствами чтения с
  экрана Arke работает (проверено с NVDA).

[Все возможности](docs/features.md) (на английском) · [Журнал изменений](CHANGELOG.md)

## Производительность

<p align="center"><img src=".github/assets/responsive.gif" alt="Arke открывает папку со 100 000 файлов, одновременно прокручивает, пересортировывает и фильтрует ее, а затем меньше чем за секунду сообщает, что сервер не в сети, пока просмотр продолжается (в реальном времени)"></p>

<table>
  <tr>
    <td width="50%" valign="top"><img src=".github/assets/search-compare.gif" alt="Поиск одного файла по всему диску C: в Проводнике, Files и Arke (скорость 3×; таймер показывает реальные секунды)"><br>Поиск одного файла на C: в Проводнике, Files и Arke</td>
    <td width="50%" valign="top"><img src=".github/assets/delete-compare.gif" alt="Отправка одной и той же папки с 20 000 файлов (2,48 ГБ) в корзину: Arke за 0,2 с, Проводник за 47,3 с, затем восстановление из корзины (скорость 5×; таймеры показывают реальные секунды)"><br>20 000 файлов в корзину в Arke и в Проводнике</td>
  </tr>
</table>

| | Arke | Для сравнения |
| --- | --- | --- |
| Построить индекс всего диска с нуля (около 4 миллионов файлов) | около 10 с, затем около 130 МБ памяти | Everything 1.4.1: 21 с, около 400 МБ |
| Найти один файл где угодно на C: | результаты появляются по мере ввода | Files 4.3: около 26 с · Проводник: нет результата за 30 с* |
| Открыть папку со 100 000 файлов | около 0,7 с, 128 МБ | File Pilot 0.8.5: 1,0–1,4 с, 563 МБ · Проводник: 2–3 с |
| Отправить 20 000 файлов (2,48 ГБ) в корзину | 0,2 с | Проводник: 47,3 с |

\* Вне папок, которые индексирует поиск Windows; внутри них Проводник находит файлы намного быстрее.
[Как это измерялось](docs/benchmarks.md) (на английском)

## Установка

Обе загрузки — один и тот же Arke, с теми же возможностями и обновлениями:

- **Установщик**: добавляет Arke в меню «Пуск» и в Параметры › Приложения, для вашей учетной записи
  без разрешения администратора или для всех пользователей.
- **Портативная версия**: один exe, который запускается из любой папки. Параметры › О программе и
  обновления › **Удалить Arke с этого компьютера** удаляет его.

Через [Scoop](https://scoop.sh), который потом сам обновляет Arke:

```bash
scoop bucket add arke https://github.com/Koimsurai/scoop-bucket
scoop install arke/arke
```

Arke проверяет GitHub на наличие новой версии примерно раз в час и устанавливает только файлы,
подписанные его собственным ключом. Для exe нет подписи кода Windows, поэтому при первом запуске
SmartScreen может запросить подтверждение.

## Вопросы и ответы

<details>
<summary><b>Затрагивает ли меня AGPL, если я просто пользуюсь программой дома или на работе?</b></summary>

Нет. Лицензия накладывает обязательства только тогда, когда вы распространяете измененный Arke (или
предоставляете его по сети); использование, в том числе внутри компании, никаких обязательств не
налагает.

</details>

<details>
<summary><b>Что он меняет в моей системе и как это убрать?</b></summary>

Ничего, пока вы сами не попросите. Установщик, дополнительная служба поиска и дополнительный
параметр «Открывать папки в Arke» пишут в реестр, и каждое из этих изменений отменяется, когда вы
удаляете Arke или отключаете параметр. В документе
[What Arke changes on your system](docs/system-changes.md) (на английском) перечислены все ключи и
файлы. Параметры › О программе и обновления › **Удалить Arke с этого компьютера** удаляет все.

</details>

<details>
<summary><b>Почему SmartScreen или мой антивирус предупреждает об этом?</b></summary>

Для exe нет подписи кода, а у нового неподписанного exe нет репутации в SmartScreen. К каждому
выпуску прилагаются контрольные суммы SHA-256 и результат проверки в VirusTotal, команда
`gh attestation verify arke-<version>.exe -R Koimsurai/Arke` подтверждает, что exe собран рабочим
процессом выпуска этого репозитория, а собрать Arke можно и самостоятельно из исходного кода.

Некоторые антивирусы блокируют каждую новую версию, пока вы ее не разрешите. Если антивирус
останавливает новую версию после обновления, Arke возвращает прежнюю версию и сообщает об этом;
разрешите `arke.exe` и обновитесь снова.

</details>

<details>
<summary><b>Будет ли версия для Linux или macOS?</b></summary>

Пока нет. `crates/core` в основном не зависит от платформы, но части, которые делают Arke быстрым в
Windows (индекс MFT, интеграция с оболочкой), специфичны для Windows. Расскажите в задаче, что вам
нужно.

</details>

## Чего Arke делать не будет

Эти просьбы возникают часто, и ответ на них определен; [причины и чем пользоваться
вместо этого](docs/what-arke-wont-do.md) (на английском).

- **Плагины, работающие внутри Arke.** Другие программы работают с ним через
  [API интеграции](docs/integration.md).
- **Внедрение кода в другие программы**, например замена их диалогов «Открыть» и «Сохранить».
- **Самостоятельный запуск от имени администратора.** Разрешение запрашивает только та операция,
  которой оно нужно.
- **Особая поддержка отдельной программы.**
- **Доступ к сети, о котором вы не просили**, и телеметрия.
- **Веб-браузер** внутри Arke.
- **Параметр на каждое предпочтение** и **все, что замедляет Arke.**
- **Pull request** — примерно до версии 1.0.

## Обратная связь

**Параметры › О программе и обновления › Сообщить о проблеме** заполняет задачу вашими версиями,
основными параметрами и последними строками журнала, удаляя из них вашу учетную запись, а также
имена компьютера, серверов и файлов. Если Arke не запускается, журнал находится в
`%LOCALAPPDATA%\Arke\arke.log`. Идеи и правки формулировок тоже приветствуются в виде
[задач](https://github.com/Koimsurai/Arke/issues).

## Сборка из исходного кода

Нужны Windows 10 или 11, инструменты сборки MSVC и rustup.

```bash
cargo arke                     # run
cargo nextest run --workspace  # tests
```

В [CONTRIBUTING.md](CONTRIBUTING.md) (на английском) описаны соглашения и процесс выпуска, в
[docs/architecture.md](docs/architecture.md) (на английском) — устройство кода.

## Политика подписи кода

Free code signing provided by [SignPath.io](https://about.signpath.io/), certificate by
[SignPath Foundation](https://signpath.org/) (бесплатная подпись кода от SignPath.io, сертификат
выдан SignPath Foundation). Коммиты, ревью и утверждение: [Koimsurai](https://github.com/Koimsurai).
Подписываются только exe, собранные процессом выпуска этого репозитория на GitHub Actions из коммита
с тегом, и каждый выпуск перед подписью утверждается вручную.

## Конфиденциальность

Arke не собирает и не отправляет никаких данных о вас или ваших файлах. Он выходит в сеть только
для проверки новой версии на GitHub (можно отключить), для ее скачивания и для доступа к сетевым
расположениям, которые вы открываете сами
([подробности](docs/system-changes.md#network-access), на английском).

## Благодарности

Arke построен на [GPUI](https://github.com/zed-industries/zed/tree/main/crates/gpui), UI-фреймворке
редактора Zed. Синтаксис поиска следует [Everything](https://www.voidtools.com/), внешний вид многим
обязан приложению [Files](https://files.community/), а боковая панель вкладок — поклон браузеру Arc.
Спасибо сообществу [LINUX DO](https://linux.do).

Arke упомянут в [технической рассылке Жуаня Ифэна №420](https://www.ruanyifeng.com/blog/2026/11/weekly-issue-420.html),
а также включен в [awesome-rust](https://github.com/rust-unofficial/awesome-rust),
[awesome-gpui](https://github.com/zed-industries/awesome-gpui) и
[AlternativeTo](https://alternativeto.net/software/arke/about/).

Имя взято из греческой мифологии: Арка — сестра-близнец Ириды, обе — крылатые вестницы.

## Лицензия

[AGPL-3.0](LICENSE). Уведомления о сторонних компонентах находятся в
[THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md), а тексты лицензий зависимостей — в
[THIRD_PARTY_LICENSES.md](THIRD_PARTY_LICENSES.md).
