# adb-rs

**Самодостаточный клиент и сервер ADB на чистом Rust — без `adb.exe`, без DLL и без асинхронного рантайма.**

[![CI](https://github.com/WUNELEZI1/adb-rs/actions/workflows/ci.yml/badge.svg)](https://github.com/WUNELEZI1/adb-rs/actions/workflows/ci.yml)
[![Rust](https://img.shields.io/badge/rust-nightly-orange.svg)](https://www.rust-lang.org/)
[![Platform](https://img.shields.io/badge/platform-Windows%20x86%20%7C%20x64%20%C2%B7%20Linux%20%C2%B7%20macOS-blue.svg)](#требования)
[![License](https://img.shields.io/badge/license-MIT-green.svg)](LICENSE)
[![Dependencies](https://img.shields.io/badge/dependencies-8%20crypto%20%2B%20fs-toolkit-blue.svg)](#зависимости)

**Языки:** [English](README.md) · [简体中文](README.zh-CN.md) · Русский

---

## Зачем нужен adb-rs

`adb-rs` сам реализует проводной протокол ADB: он не вызывает `adb.exe` от Google и не
линкуется с `AdbWinApi.dll` или `libusb`. Это один исполняемый файл (~1 МБ), который
собирается и работает офлайн благодаря зафиксированным (vendored) зависимостям.

Проект создан для случаев, когда поведение ADB должно быть **точно таким же**, как у
официального инструмента, — с проверкой кадр за кадром, а не «примерно похоже»:

- **Совпадение на уровне протокола.** 24-байтовый заголовок, CNXN/AUTH/OPEN/OKAY/FAIL/WRTE/CLSE,
  семантика `A_VERSION_SKIP_CHECKSUM` и AOSP-контрольная сумма **суммой байтов** `data_check`
  (а не CRC-32), которую проверяет старый adbd.
- **Согласование возможностей.** `shell_v2`, `stat_v2`, `sendrecv_v2` и `ls_v2` используются
  только если устройство их объявляет; Android 5.0 автоматически переключается на сервисы v1.
- **Сопряжение по Wi-Fi.** Полная реализация `pair`: TLS 1.3 + SPAKE2 (edwards25519) +
  AES-128-GCM, включая метку экспортёра BoringSSL `"adb-label\0"`, на которой ошибаются
  большинство переписанных реализаций.

## Возможности

| Область | Что реализовано |
| --- | --- |
| Транспорт | USB: нативный WinUSB/`androidusb.sys` в Windows, `nusb` (usbfs/IOKit) в Linux/macOS; ADB поверх TCP |
| Протокол | CNXN/AUTH/OPEN/WRTE/OKAY/CLSE/FAIL, host-сервисы, forward и reverse |
| Передача файлов | SYNC v1 и v2 (`sendrecv_v2`, `stat_v2`, сжатие `-z lz4`), рекурсивные push/pull, `--sync`, `-a` |
| Shell | `shell_v2` с разделением stdout/stderr и кодами возврата, PTY, передача stdin |
| Сопряжение | Android 11+ `pair` через TLS 1.3 + SPAKE2 + AES-128-GCM |
| Обнаружение | `mdns check` / `mdns services` (mDNS PTR/SRV/A) |
| Локализация | По умолчанию английский; `--language` / `ADB_LANG` для zh-CN, fr, ru, es, ar |
| Дополнительно | `backup`/`restore`, `install-multiple`, `bugreport`, `sideload`, `keygen`, `emu` |

## Быстрый старт

```bat
:: список устройств (USB и TCP)
adb-rs.exe devices -l

:: shell, отправка и получение файлов
adb-rs.exe -s <serial> shell "getprop ro.build.version.release"
adb-rs.exe -s <serial> push .\app.apk /data/local/tmp/app.apk
adb-rs.exe -s <serial> pull /data/local/tmp/log.txt .\log.txt

:: отладка по Wi-Fi: сопряжение, затем подключение
adb-rs.exe pair 192.168.1.42:37123
adb-rs.exe connect 192.168.1.42:5555
```

## Команды

```
devices [-l]                список устройств (-l: product/model/device/transport_id)
connect <host:port>         подключиться к TCP-устройству
disconnect [host:port]      отключить одно или все TCP-устройства
shell [cmd...]              интерактивный shell или одна команда (shell v2)
push <local> <remote>       отправить файлы или каталоги
pull <remote> <local>       получить файлы или каталоги
install [-rdsg] [--instant] <apk>
install-multiple <apk>...   установка split-APK
uninstall [-k] <pkg>
bugreport [path]            сформировать и забрать отчёт
sync [-l] [partition...]    отправить разделы из $ANDROID_PRODUCT_OUT
logcat / screencap / ls / jdwp
forward / reverse           проброс портов (list/remove/remove-all)
usb / reconnect / attach / detach
remount / disable-verity / enable-verity
keygen <file>               создать пару ключей ADB
mdns check|services         обнаружение отладки по Wi-Fi
pair <host:port> [code]     сопряжение по Wi-Fi
sideload <zip>
root / unroot / reboot [mode] / tcpip <port>
emu <cmd>                   консоль эмулятора
wait-for-device [kind]      ждать подключения (device|usb|local)
backup / restore            устаревшее резервное копирование (Android 12+)
start-server / kill-server
```

Полный список — `adb-rs.exe --help` (на активном языке).

## Архитектура

```
+-----------+      протокол host (5037)      +-------------+      протокол ADB      +--------+
|  adb-rs   | <---------------------------> | adb-rs      | <-------------------> | adbd   |
|  клиент   |                                | сервер      |   USB / TCP           | уст-во |
+-----------+                                +-------------+                       +--------+
                                                   |
                                        transport-actor на устройство
                                        (одна очередь событий, sync-рантайм)
```

- `src/cli.rs` — рукописный разбор аргументов и перечисление `Commands` (без clap).
- `src/command/` — по модулю на семейство подкоманд (`push`/`pull`/`ls`, `install`/`uninstall`,
  `shell`, `sync`, `backup`/`restore`, host-запросы, ...).
- `src/runtime.rs` — синхронный рантайм (~260 строк, `Mutex + Condvar`): ограниченный mpsc,
  oneshot, `Notify`, двунаправленные каналы. Полностью заменяет tokio.
- `src/winapi.rs` — рукописные FFI Win32 с проверками раскладки на этапе компиляции (x86/x64).
- `src/transport/` — кадрирование ADB, рукопожатие, согласование возможностей, мультиплексирование.
- `src/server/` — диспетчер host-сервисов, forward/reverse, разбор `host-serial:`.
- `src/protocol/` — SYNC v1/v2, кадры shell v2, push/pull, exec.
- `src/pair/` — TLS 1.3, SPAKE2, X.509, пакеты сопряжения.

## Совместимость с AOSP adb

Все расхождения находились и устранялись путём захвата реальных байтов официального adb и их
воспроизведения, а не догадок. Главное:

- `data_check` — это **сумма байтов**, а не CRC-32. Старый adbd (API < 30) её проверяет;
  CRC-32 приводил к молчаливому провалу рукопожатия. Исправлено и закреплено тестом.
- `shell,v2:` отклоняется с `CLSE` на устройствах без `shell_v2`; теперь выполняется
  откат к `shell:`.
- `ls_v2` использует `LIS2`/`DNT2` с фиксированным заголовком **72 байта**, а не 68.
- Сервисные строки `backup`/`restore` — `backup: '-all' '-apk'` и `restore:` (не base64).
- Хеши файлов при передаче совпадают с официальным инструментом.

Проверено на эмуляторах API 21/27/30/36 и реальном adbd: матрица из 63 команд совпадает,
хеши файлов совпадают, вывод `ls` побайтно идентичен.

## Требования

- Windows 10/11 (x86/x64), Linux или macOS.
- Windows: интерфейс ADB должен быть привязан к WinUSB (обычно так при включённой отладке по USB) — это нативный быстрый путь.
- Linux: нужен доступ к `/dev/bus/usb` (например, udev-правило `SUBSYSTEM=="usb", MODE="0660", GROUP="plugdev"`). macOS: дополнительных прав для USB не требуется.
- В Windows нет DLL кроме системных; в Linux/macOS USB работает через vendored `nusb` на чистом Rust.

## Сборка

```bash
# офлайн-сборка; зависимости зафиксированы (vendored)
export RUSTUP_HOME=<workdir>/.rustup CARGO_HOME=<workdir>/.cargo

# Релизные цели (MSVC; MinGW не нужен)
cargo +nightly build --release --target x86_64-pc-windows-msvc --offline
cargo +nightly build --release --target i686-pc-windows-msvc  --offline

# Linux / macOS (USB через nusb)
cargo +nightly build --release --offline

# Цели GNU только для запуска тестов под wine из Linux
cargo +nightly build --release --target x86_64-pc-windows-gnu --offline
cargo +nightly build --release --target i686-pc-windows-gnu  --offline
```

### Зависимости

Восемь crate'ов криптографии на чистом Rust (`rsa`, `pkcs1`, `pkcs8`, `crypto-bigint`, `sha1`,
`sha2`, `curve25519-dalek`, `rand`) — без C-тулчейна, OpenSSL и асинхронного рантайма — а также
соседний [fs_toolkit-rs](https://github.com/WUNELEZI1/fs_toolkit-rs) для потокового LZ4.
HMAC-SHA256, HKDF-SHA256 и AES-128-GCM реализованы в репозитории (`src/crypto`) поверх `sha2`.
Всё остальное (разбор CLI, ошибки, логирование, hex, FFI, каналы, протокол ADB) реализовано здесь.

## Тестирование

```bash
cargo +nightly fmt --all -- --check
cargo +nightly clippy --target x86_64-pc-windows-gnu --all-targets --offline -- -D warnings
cargo +nightly test   --target x86_64-unknown-linux-gnu --offline   # 134 теста (116 юнит + 11 e2e + 7 features)
```

`tests/e2e.rs` запускает собранный бинарник против `scripts/fake-adbd.py` — небольшого
Python-стаба с CNXN, `sync:` (v1/v2, LZ4, ls_v2) и минимальным shell, — поэтому push/pull/ls/shell
и `install-multiple` проверяются без устройства. Каждый тест получает собственный
порт демона (`ANDROID_ADB_SERVER_PORT`, как в AOSP adb) и пропускается, если Python недоступен.
Стаб можно использовать и вручную:

```bash
python3 scripts/fake-adbd.py --port 0 --root /tmp/fake-root --verbose
ANDROID_ADB_SERVER_PORT=15037 adb-rs connect 127.0.0.1:<напечатанный порт>
```

`scripts/vusb/run_matrix.py` запускает Wine-матрицу виртуального USB (обычное устройство,
нестандартные эндпоинты, асимметричный размер пакетов IN/OUT, отказ CDC-ACM serial,
AUTH с известным ключом и первичным подтверждением, TCP-контроль) для adb-rs и официального adb.

CI (`.github/workflows/ci.yml`) выполняет: Linux fmt/clippy/тесты/фейковый adbd (`check`),
нативные тесты Windows (`windows-test`), сборки Windows x64/x86 и e2e-задачу на реальном
эмуляторе Android (`emulator-e2e`) для API 21 и 36: `scripts/emulator-e2e.sh` работает с adbd
эмулятора через `connect 127.0.0.1:<port>`, проверяя push/pull (v1/v2/LZ4), ls и shell.
Релизы по тегам по-прежнему делает только `release.yml` (сборка и публикация).

## Известные ограничения

- Поддерживается только **LZ4** (`push`/`pull -z lz4`). Brotli и Zstandard возвращают явную
  ошибку вместо тихого отката к передаче без сжатия. Кодек самодостаточный (чистый Rust, без
  новых зависимостей): ~580 МБ/с сжатие и ~1050 МБ/с распаковка на 16 МиБ, узким местом
  остаётся USB.
- Строка `total` в `adb ls -l` вычисляется по байтам; `st_blocks` недоступен через SYNC v1.
- `backup`/`restore` сохранены для совместимости команд, но в Android 12+ они устарели и
  требуют подтверждения на экране устройства (тайм-аут 10 с).
- В Windows USB использует нативный WinUSB и проверен под Wine через WinUSB/SetupAPI-шим и виртуальное устройство (`scripts/vusb/`); перед релизом всё ещё рекомендуется проверка на реальном Windows. В Linux/macOS USB использует `nusb`, сборка/типизация проверяются в CI для обеих целей; реальную проверку на устройствах также стоит повторить.
- adb-rs и официальный adb занимают `127.0.0.1:5037`; запускайте их по очереди.

## Лицензия

MIT — см. [LICENSE](LICENSE).
