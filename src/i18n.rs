//! CLI output internationalisation (i18n).
//!
//! Defaults to `en-US`; supports `en/en-US`, `zh-CN`, `fr/fr-FR`, `ru/ru-RU`, `es/es-ES`, `ar/ar-SA`.
//! Priority: `--language <LANG>` (anywhere on the command line) > `ADB_LANG`. The system locale is intentionally ignored so output is English by default.
//! Device-side output (shell/logcat echoes, ADB protocol lines) passes through untranslated.

use std::sync::atomic::{AtomicUsize, Ordering};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Lang {
    En = 0,
    ZhCn = 1,
    Fr = 2,
    Ru = 3,
    Es = 4,
    Ar = 5,
}

const LANG_COUNT: usize = 6;
static CURRENT: AtomicUsize = AtomicUsize::new(Lang::En as usize);

pub fn lang() -> Lang {
    match CURRENT.load(Ordering::SeqCst) {
        1 => Lang::ZhCn,
        2 => Lang::Fr,
        3 => Lang::Ru,
        4 => Lang::Es,
        5 => Lang::Ar,
        _ => Lang::En,
    }
}

pub fn parse(s: &str) -> Option<Lang> {
    let v = s.trim().to_ascii_lowercase().replace('_', "-");
    match v.as_str() {
        "en" | "en-us" | "en-gb" | "english" => Some(Lang::En),
        "zh" | "zh-cn" | "zh-hans" | "zh-sg" | "chinese" => Some(Lang::ZhCn),
        "fr" | "fr-fr" | "fr-ca" | "french" => Some(Lang::Fr),
        "ru" | "ru-ru" | "russian" => Some(Lang::Ru),
        "es" | "es-es" | "es-mx" | "es-ar" | "spanish" => Some(Lang::Es),
        "ar" | "ar-sa" | "ar-eg" | "arabic" => Some(Lang::Ar),
        _ => None,
    }
}

fn set(l: Lang) {
    CURRENT.store(l as usize, Ordering::SeqCst);
}

/// Extract `--language/--lang` (anywhere) and return the remaining arguments.
pub fn extract_from_args(args: Vec<String>) -> Vec<String> {
    let mut out = Vec::with_capacity(args.len());
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        let inline = a
            .strip_prefix("--language=")
            .or_else(|| a.strip_prefix("--lang="));
        if let Some(v) = inline {
            if let Some(l) = parse(v) {
                set(l);
            } else {
                eprintln!("adb-rs: warning: unsupported language '{v}', using en-US");
            }
            i += 1;
        } else if a == "--language" || a == "--lang" {
            if let Some(v) = args.get(i + 1) {
                if let Some(l) = parse(v) {
                    set(l);
                } else {
                    eprintln!("adb-rs: warning: unsupported language '{v}', using en-US");
                }
                i += 2;
            } else {
                eprintln!("adb-rs: warning: --language requires a value, using en-US");
                i += 1;
            }
        } else {
            out.push(a.clone());
            i += 1;
        }
    }
    out
}

/// Environment override: `ADB_LANG` only.
///
/// The tool defaults to English regardless of the system locale; users opt in
/// to another language explicitly via `--language` or `ADB_LANG`.
pub fn detect_env() {
    for var in ["ADB_LANG"] {
        if let Ok(v) = std::env::var(var) {
            let head = v.split(['.', '@']).next().unwrap_or("");
            if let Some(l) = parse(head) {
                set(l);
                return;
            }
        }
    }
}

static MSGS: &[(&str, [&str; LANG_COUNT])] = &[
    (
        "usage_reverse",
        [
            "usage: adb-rs reverse [--list | --remove <local> | --remove-all] <local> <remote>",
            "用法: adb-rs reverse [--list | --remove <local> | --remove-all] <local> <remote>",
            "usage : adb-rs reverse [--list | --remove <local> | --remove-all] <local> <remote>",
            "использование: adb-rs reverse [--list | --remove <local> | --remove-all] <local> <remote>",
            "uso: adb-rs reverse [--list | --remove <local> | --remove-all] <local> <remote>",
            "الاستخدام: adb-rs reverse [--list | --remove <local> | --remove-all] <local> <remote>",
        ],
    ),
    (
        "usage_forward",
        [
            "usage: adb-rs forward [--list | --remove <local> | --remove-all] <local> <remote>",
            "用法: adb-rs forward [--list | --remove <local> | --remove-all] <local> <remote>",
            "usage : adb-rs forward [--list | --remove <local> | --remove-all] <local> <remote>",
            "использование: adb-rs forward [--list | --remove <local> | --remove-all] <local> <remote>",
            "uso: adb-rs forward [--list | --remove <local> | --remove-all] <local> <remote>",
            "الاستخدام: adb-rs forward [--list | --remove <local> | --remove-all] <local> <remote>",
        ],
    ),
    (
        "wait_kind_unknown",
        [
            "unknown wait-for kind: {0} (expected device|usb|local)",
            "未知的 wait-for 类型: {0}（应为 device|usb|local）",
            "type de wait-for inconnu : {0} (attendu : device|usb|local)",
            "неизвестный тип wait-for: {0} (ожидается device|usb|local)",
            "tipo de wait-for desconocido: {0} (esperado: device|usb|local)",
            "نوع wait-for غير معروف: {0} (المتوقع: device|usb|local)",
        ],
    ),
];

pub fn t(key: &str) -> &'static str {
    let idx = lang() as usize;
    for (k, texts) in MSGS {
        if *k == key {
            return texts[idx];
        }
    }
    ""
}

pub fn tr(key: &str, args: &[&str]) -> String {
    let mut s = t(key).to_string();
    for (i, a) in args.iter().enumerate() {
        s = s.replace(&format!("{{{i}}}"), a);
    }
    s
}

/// Full help text in the active language.
pub fn help() -> &'static str {
    match lang() {
        Lang::En => HELP_EN,
        Lang::ZhCn => HELP_ZH_CN,
        Lang::Fr => HELP_FR,
        Lang::Ru => HELP_RU,
        Lang::Es => HELP_ES,
        Lang::Ar => HELP_AR,
    }
}

const HELP_EN: &str = r#"adb-rs 0.1.0
Pure-Rust ADB client & server (no adb.exe dependency)

Usage: adb-rs [OPTIONS] <COMMAND>

Commands:
  devices            List connected devices
  connect <target>   Connect to a TCP device (host:port)
  disconnect [target] Disconnect a TCP device (host:port) or all
  shell [command...] Run a shell command on the device (interactive if empty)
                     options: --term <TERM>, --cols <N>, --rows <N>
  push <local> <remote>  Push a local file to the device
  pull <remote> <local>  Pull a file from the device
  install <apk>      Install an APK
  backup [-f FILE] [opts] [PKG...]  Back up app data (deprecated)
  restore <file>     Restore a backup archive (deprecated)
  reboot [mode]      Reboot the device (bootloader/recovery/...)
  logcat             Stream device logcat
  ls [options] <remote>  List a device directory (-l long format, -R recursive)
  wait-for-device [KIND]  Wait until a device is online (device|usb|local, --timeout <s>)
  screencap [output] Capture the device screen to a PNG file
  emu <command...>   Send a command to the emulator console
  jdwp               List debuggable Java process ids
  tcpip <port>       Restart adbd listening on TCP <port>
  reverse [options]  Device-side port forwarding (inverse of forward)
  forward [options]  Forward a local TCP port to a device port
  root               Restart adbd as root
  unroot             Restart adbd, dropping root privileges
  exec-out <command...> Run a command and stream raw binary output
  kill-server        Stop the adb-rs server
  help               Show this help

Options:
  -s, --serial <SERIAL>  Target device serial (like adb -s)
      --debug            Verbose debug logging (USB enumeration, handshake, transfers)
      --language <LANG>  Output language: en-US (default), zh-CN, fr-FR, ru-RU, es-ES, ar-SA
  -h, --help             Show help
  -V, --version          Show version
"#;

const HELP_ZH_CN: &str = r#"adb-rs 0.1.0
纯 Rust 实现的 ADB 客户端与服务端（不依赖 adb.exe）

用法: adb-rs [选项] <命令>

命令:
  devices            列出已连接的设备
  connect <target>   连接 TCP 设备（host:port）
  disconnect [target] 断开 TCP 设备（host:port）或全部断开
  shell [command...] 在设备上执行 shell 命令（留空进入交互式 shell）
                     选项: --term <TERM>, --cols <N>, --rows <N>
  push <local> <remote>  推送本地文件到设备
  pull <remote> <local>  从设备拉取文件
  install <apk>      安装 APK
  backup [-f 文件] [选项] [包名...]  备份应用数据（已废弃）
  restore <文件>     恢复备份归档（已废弃）
  reboot [mode]      重启设备（bootloader/recovery/...）
  logcat             实时输出设备 logcat
  ls [options] <remote>  列出设备目录（-l 长格式，-R 递归）
  wait-for-device [KIND]  等待设备上线（device|usb|local，--timeout <秒>）
  screencap [output] 截取设备屏幕保存为 PNG
  emu <command...>   向模拟器控制台发送命令
  jdwp               列出可调试的 Java 进程 id
  tcpip <port>       重启 adbd 并监听 TCP <port>
  reverse [options]  设备侧端口转发（forward 的反向）
  forward [options]  将本地 TCP 端口转发到设备端口
  root               以 root 重启 adbd
  unroot             重启 adbd 并放弃 root 权限
  exec-out <command...> 执行命令并以原始二进制流输出
  kill-server        停止 adb-rs 服务端
  help               显示本帮助

选项:
  -s, --serial <SERIAL>  目标设备序列号（同 adb -s）
      --debug            详细调试日志（USB 枚举、握手、传输细节）
      --language <LANG>  输出语言：en-US（默认）、zh-CN、fr-FR、ru-RU、es-ES、ar-SA
  -h, --help             显示帮助
  -V, --version          显示版本
"#;

const HELP_FR: &str = r#"adb-rs 0.1.0
Client & serveur ADB en Rust pur (sans adb.exe)

Usage : adb-rs [OPTIONS] <COMMANDE>

Commandes :
  devices            Liste les appareils connectés
  connect <target>   Connecte un appareil TCP (host:port)
  disconnect [target] Déconnecte un appareil TCP (host:port) ou tous
  shell [command...] Exécute une commande shell (interactif si vide)
                     options : --term <TERM>, --cols <N>, --rows <N>
  push <local> <remote>  Envoie un fichier local vers l'appareil
  pull <remote> <local>  Récupère un fichier depuis l'appareil
  install <apk>      Installe un APK
  backup [-f FICHIER] [opts] [PKG...]  Sauvegarde des données (obsolète)
  restore <fichier>  Restaure une sauvegarde (obsolète)
  reboot [mode]      Redémarre l'appareil (bootloader/recovery/...)
  logcat             Flux logcat de l'appareil
  ls [options] <remote>  Liste un répertoire de l'appareil (-l long, -R récursif)
  wait-for-device [KIND]  Attend qu'un appareil soit en ligne (device|usb|local, --timeout <s>)
  screencap [output] Capture l'écran de l'appareil en PNG
  emu <command...>   Envoie une commande à la console de l'émulateur
  jdwp               Liste les pid des processus Java débogables
  tcpip <port>       Redémarre adbd en écoute TCP sur <port>
  reverse [options]  Redirection de port côté appareil (inverse de forward)
  forward [options]  Redirige un port TCP local vers l'appareil
  root               Redémarre adbd en root
  unroot             Redémarre adbd sans privilèges root
  exec-out <command...> Exécute une commande et sort le flux binaire brut
  kill-server        Arrête le serveur adb-rs
  help               Affiche cette aide

Options :
  -s, --serial <SERIAL>  Numéro de série de l'appareil cible (comme adb -s)
      --debug            Journalisation détaillée (énumération USB, handshake, transferts)
      --language <LANG>  Langue de sortie : en-US (défaut), zh-CN, fr-FR, ru-RU, es-ES, ar-SA
  -h, --help             Affiche l'aide
  -V, --version          Affiche la version
"#;

const HELP_RU: &str = r#"adb-rs 0.1.0
ADB-клиент и сервер на чистом Rust (без adb.exe)

Использование: adb-rs [ОПЦИИ] <КОМАНДА>

Команды:
  devices            Список подключённых устройств
  connect <target>   Подключить TCP-устройство (host:port)
  disconnect [target] Отключить TCP-устройство (host:port) или все
  shell [command...] Выполнить shell-команду на устройстве (интерактивно, если пусто)
                     опции: --term <TERM>, --cols <N>, --rows <N>
  push <local> <remote>  Отправить локальный файл на устройство
  pull <remote> <local>  Скачать файл с устройства
  install <apk>      Установить APK
  backup [-f ФАЙЛ] [опции] [PKG...]  Резервная копия (устарело)
  restore <файл>     Восстановить из копии (устарело)
  reboot [mode]      Перезагрузить устройство (bootloader/recovery/...)
  logcat             Поток logcat устройства
  ls [options] <remote>  Список файлов каталога устройства (-l подробно, -R рекурсивно)
  wait-for-device [KIND]  Ждать появления устройства (device|usb|local, --timeout <с>)
  screencap [output] Снимок экрана устройства в PNG
  emu <command...>   Отправить команду консоли эмулятора
  jdwp               Список pid отлаживаемых Java-процессов
  tcpip <port>       Перезапустить adbd с прослушиванием TCP <port>
  reverse [options]  Проброс портов со стороны устройства (обратный к forward)
  forward [options]  Проброс локального TCP-порта на устройство
  root               Перезапустить adbd с правами root
  unroot             Перезапустить adbd без прав root
  exec-out <command...> Выполнить команду с выводом сырого бинарного потока
  kill-server        Остановить сервер adb-rs
  help               Показать эту справку

Опции:
  -s, --serial <SERIAL>  Серийный номер целевого устройства (как adb -s)
      --debug            Подробное журналирование (USB-перечисление, рукопожатие, передачи)
      --language <LANG>  Язык вывода: en-US (по умолчанию), zh-CN, fr-FR, ru-RU, es-ES, ar-SA
  -h, --help             Показать справку
  -V, --version          Показать версию
"#;

const HELP_ES: &str = r#"adb-rs 0.1.0
Cliente y servidor ADB en Rust puro (sin adb.exe)

Uso: adb-rs [OPCIONES] <COMANDO>

Comandos:
  devices            Lista los dispositivos conectados
  connect <target>   Conecta a un dispositivo TCP (host:port)
  disconnect [target] Desconecta un dispositivo TCP (host:port) o todos
  shell [command...] Ejecuta un comando shell en el dispositivo (interactivo si vacío)
                     opciones: --term <TERM>, --cols <N>, --rows <N>
  push <local> <remote>  Envía un archivo local al dispositivo
  pull <remote> <local>  Descarga un archivo del dispositivo
  install <apk>      Instala un APK
  backup [-f ARCHIVO] [opts] [PKG...]  Copia de datos (obsoleto)
  restore <archivo>  Restaurar una copia (obsoleto)
  reboot [mode]      Reinicia el dispositivo (bootloader/recovery/...)
  logcat             Transmite el logcat del dispositivo
  ls [options] <remote>  Lista un directorio del dispositivo (-l largo, -R recursivo)
  wait-for-device [KIND]  Espera hasta que un dispositivo esté en línea (device|usb|local, --timeout <s>)
  screencap [output] Captura la pantalla del dispositivo a PNG
  emu <command...>   Envía un comando a la consola del emulador
  jdwp               Lista los pid de procesos Java depurables
  tcpip <port>       Reinicia adbd escuchando en TCP <port>
  reverse [options]  Redirección de puertos del lado del dispositivo (inversa de forward)
  forward [options]  Redirige un puerto TCP local al dispositivo
  root               Reinicia adbd como root
  unroot             Reinicia adbd sin privilegios root
  exec-out <command...> Ejecuta un comando y emite salida binaria cruda
  kill-server        Detiene el servidor adb-rs
  help               Muestra esta ayuda

Opciones:
  -s, --serial <SERIAL>  Número de serie del dispositivo (como adb -s)
      --debug            Registro detallado (enumeración USB, handshake, transferencias)
      --language <LANG>  Idioma de salida: en-US (por defecto), zh-CN, fr-FR, ru-RU, es-ES, ar-SA
  -h, --help             Muestra la ayuda
  -V, --version          Muestra la versión
"#;

const HELP_AR: &str = r#"adb-rs 0.1.0
عميل وخادم ADB مكتوب بلغة Rust خالصة (بدون adb.exe)

الاستخدام: adb-rs [خيارات] <أمر>

الأوامر:
  devices            عرض الأجهزة المتصلة
  connect <target>   الاتصال بجهاز TCP (host:port)
  disconnect [target] قطع الاتصال بجهاز TCP (host:port) أو بالكل
  shell [command...] تنفيذ أمر shell على الجهاز (تفاعلي عند تركه فارغًا)
                     الخيارات: --term <TERM>, --cols <N>, --rows <N>
  push <local> <remote>  دفع ملف محلي إلى الجهاز
  pull <remote> <local>  سحب ملف من الجهاز
  install <apk>      تثبيت APK
  backup [-f ملف] [خيارات] [PKG...]  نسخ احتياطي (مهمل)
  restore <ملف>     استعادة نسخة احتياطية (مهمل)
  reboot [mode]      إعادة تشغيل الجهاز (bootloader/recovery/...)
  logcat             بث logcat من الجهاز
  ls [options] <remote>  عرض دليل على الجهاز (-l تفصيلي، -R متكرر)
  wait-for-device [KIND]  انتظار اتصال جهاز (device|usb|local، --timeout <ثانية>)
  screencap [output] التقاط شاشة الجهاز إلى ملف PNG
  emu <command...>   إرسال أمر إلى وحدة تحكم المحاكي
  jdwp               عرض معرّفات عمليات Java القابلة للتصحيح
  tcpip <port>       إعادة تشغيل adbd للاستماع على TCP <port>
  reverse [options]  توجيه المنافذ من جانب الجهاز (عكس forward)
  forward [options]  توجيه منفذ TCP محلي إلى منفذ الجهاز
  root               إعادة تشغيل adbd بصلاحيات root
  unroot             إعادة تشغيل adbd بدون صلاحيات root
  exec-out <command...> تنفيذ أمر وإخراج بيانات ثنائية خام
  kill-server        إيقاف خادم adb-rs
  help               عرض هذه المساعدة

الخيارات:
  -s, --serial <SERIAL>  الرقم التسلسلي للجهاز المستهدف (مثل adb -s)
      --debug            سجلات تصحيح مفصلة (تعداد USB والمصافحة والنقل)
      --language <LANG>  لغة الإخراج: en-US (افتراضي)، zh-CN، fr-FR، ru-RU، es-ES، ar-SA
  -h, --help             عرض المساعدة
  -V, --version          عرض الإصدار
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_aliases() {
        assert_eq!(parse("en-US"), Some(Lang::En));
        assert_eq!(parse("zh-CN"), Some(Lang::ZhCn));
        assert_eq!(parse("fr"), Some(Lang::Fr));
        assert_eq!(parse("ru-RU"), Some(Lang::Ru));
        assert_eq!(parse("es"), Some(Lang::Es));
        assert_eq!(parse("ar-SA"), Some(Lang::Ar));
        assert_eq!(parse("zh-TW"), None);
    }

    #[test]
    fn extract_language_anywhere() {
        let rest = extract_from_args(vec!["devices".into(), "--language".into(), "zh-CN".into()]);
        assert_eq!(rest, vec!["devices".to_string()]);
        assert_eq!(lang(), Lang::ZhCn);
        set(Lang::En);
    }

    #[test]
    fn help_has_language_option_in_all_langs() {
        for l in [Lang::En, Lang::ZhCn, Lang::Fr, Lang::Ru, Lang::Es, Lang::Ar] {
            set(l);
            assert!(help().contains("adb-rs"));
            assert!(help().contains("--language"));
        }
        set(Lang::En);
    }
}
