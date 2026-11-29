// Stereo Disk Sync — бесплатный двусторонний синк папки ПК <-> Яндекс.Диск через rclone.
// MVP v0.1: OAuth-вход, выбор одной папки, фоновый СКРЫТЫЙ bisync, автозапуск.

use std::fs;
use std::io::{Read, Write as _};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::Duration;

use base64::Engine as _;
use sha2::{Digest, Sha256};

use serde::{Deserialize, Serialize};
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Manager, WindowEvent};
use tauri_plugin_autostart::ManagerExt;
use tauri_plugin_opener::OpenerExt;

// Наше OAuth-приложение Яндекса («Stereo Disk Sync»). CLIENT_ID публичен по дизайну
// OAuth (его шить в бинарь нормально). CLIENT_SECRET УБРАН: вход идёт по PKCE,
// секрет на клиенте не нужен (см. 24-17, спайк подтвердил secret-less 08.06.2026).
const CLIENT_ID: &str = "aeb00998c72a4a078e25bbcc3ca82667";
const REDIRECT_PORT: u16 = 53682; // loopback-редирект OAuth (совпадает с зарегистрированным в консоли)
const REMOTE_NAME: &str = "ydisk";
const REMOTE_SUBDIR: &str = "StereoDiskSync"; // папка на Я.Диске, куда кладём синки
const FREE_INTERVAL_SECS: u64 = 300; // Free: автосинк раз в 5 минут
const SUB_INTERVAL_SECS: u64 = 180; // Подписка (канал): раз в 3 минуты
const PRO_INTERVAL_SECS: u64 = 5; // Pro: почти мгновенно (guard не даст наложиться)

#[cfg(windows)]
const CREATE_NO_WINDOW: u32 = 0x0800_0000;

fn default_sync_mode() -> String { "folder".to_string() }

// Одна синхронизируемая пара «локальная папка ↔ раздел облака».
#[derive(Serialize, Deserialize, Clone, Default)]
struct FolderCfg {
    local: String,
    remote: String,
    #[serde(default)]
    initialized: bool, // первый --resync для этой пары уже сделан
    #[serde(default)]
    upload_only: bool, // «архив»: rclone copy ПК→облако, удаление на ПК НЕ трогает облако (24-87)
}

#[derive(Serialize, Deserialize, Clone, Default)]
struct Settings {
    // Легаси-поля (одиночная папка). С мультипапками = зеркало folders[0]; оставлены
    // для миграции и для функций, читающих одиночный путь (clear_stale_locks/scan_links).
    local_path: String,
    remote_path: String,
    initialized: bool,
    paused: bool,
    #[serde(default)]
    autostart_set: bool, // автозапуск уже выставлен по умолчанию (один раз)
    #[serde(default = "default_sync_mode")]
    sync_mode: String, // "folder" | "full_disk"
    #[serde(default)]
    device_id: String, // анонимный UUID для аналитики
    #[serde(default)]
    folders: Vec<FolderCfg>, // источник правды: что синкать (в full_disk — одна запись)
    #[serde(default)]
    token: String, // стабильный токен человека (из бота); по нему сервер отдаёт права
    #[serde(default)]
    telegram_linked: bool,
    #[serde(default)]
    lic_cache: String, // закэшированная подписанная лицензия (payload b64url)
    #[serde(default)]
    lic_sig: String, // подпись кэша
    #[serde(default)]
    lic_at: i64, // когда кэш получен (unix-сек) — для грейса
    #[serde(default)]
    telemetry_off: bool, // opt-out анонимной аналитики (по умолчанию false = вкл)
    #[serde(default)]
    follow_links: bool, // Pro: следовать по симлинкам (--copy-links) + корзина-страховка
    #[serde(default)]
    founder_seen: bool, // разовый founder-баннер (ранние = Pro за подписку) уже показан
    #[serde(default)]
    installed_version: String, // версия последнего запуска — детект апгрейда «старичка»
}

#[derive(Serialize, Clone, Default)]
struct SyncStatus {
    ok: bool,
    message: String,
    time: String,
}

#[derive(Default)]
struct AppState {
    settings: Mutex<Settings>,
    last: Mutex<SyncStatus>,
    syncing: Mutex<bool>,
    shutdown: AtomicBool, // выставляется при выходе: фоновый поток должен остановиться
    links_warn: Mutex<String>, // предупреждение о ссылках в выбранной папке ("" = нет)
    cloud: Mutex<CloudProfile>,
    folder_status: Mutex<Vec<SyncStatus>>, // статус по каждой папке (выровнен по settings.folders)
    last_ev: Mutex<(String, String)>, // (action, msg) последнего sync-события — дедуп, чтобы не флудить
    last_heartbeat: Mutex<String>, // дата последнего суточного heartbeat (YYYY-MM-DD) — DAU без недосчёта
    show_founder: Mutex<bool>, // показать разовый founder-баннер ранним (вычисляется в setup)
    consec_fail: Mutex<u32>,   // подряд неуспешных синков -> backoff интервала (24-74)
}

#[derive(Serialize)]
struct AppView {
    authed: bool,
    configured: bool,
    local_path: String,
    autostart: bool,
    paused: bool,
    syncing: bool,
    last: SyncStatus,
    sync_mode: String,
    links_warn: String,
    version: String,
    cloud_display_name: String,
    cloud_login: String,
    cloud_used: String, // человекочитаемо, "" = неизвестно
    cloud_total: String,
    cloud_free: String,
    cloud_pct: u8,      // заполненность 0..100 для мини-бара
    folders: Vec<FolderView>, // список синкаемых папок + статус каждой
    pro: bool,           // доступны Pro-фичи
    plan: String,        // "free" | "channel" | "pro" | "ultimate"
    max_folders: u32,    // лимит папок текущего тарифа
    has_token: bool,     // введён ли токен
    telegram_linked: bool,
    token_tail: String,  // последние 4 символа токена для маски «●●●2457» ("" если нет)
    telemetry_off: bool, // opt-out анонимной аналитики
    follow_links: bool,  // следовать по симлинкам (Pro)
    show_founder: bool,  // разовый founder-баннер ранним (Pro за подписку)
    needs_reauth: bool,  // последний синк упал из-за протухшего токена Яндекса -> баннер «войти заново» (Fix B)
    first_full_sync: bool, // идёт ПЕРВАЯ полная синхронизация «весь Диск» -> инфо-баннер «это может занять время» (Fix C)
    device_id: String,   // для early-ссылки ?start=early_<device_id>
}

// Папка + её статус для UI (одна карточка на папку).
#[derive(Serialize)]
struct FolderView {
    local: String,
    remote: String,
    initialized: bool,
    upload_only: bool, // «архив»-режим (только выгрузка)
    ok: bool,
    message: String,
    time: String,
}

// ---------- пути ----------

fn config_dir(app: &AppHandle) -> PathBuf {
    let dir = app
        .path()
        .app_config_dir()
        .unwrap_or_else(|_| PathBuf::from("."));
    fs::create_dir_all(&dir).ok();
    dir
}

fn rclone_conf(app: &AppHandle) -> PathBuf {
    config_dir(app).join("rclone.conf")
}

fn settings_file(app: &AppHandle) -> PathBuf {
    config_dir(app).join("settings.json")
}

// Лог лежит в ОТДЕЛЬНОЙ подпапке logs/ — НЕ рядом с rclone.conf. Иначе, когда
// юзер архивирует папку приложения для поддержки, в архив попадает rclone.conf
// с OAuth-токеном (так уже утекал токен, см. 24-30). В logs/ секретов нет.
fn logs_dir(app: &AppHandle) -> PathBuf {
    let dir = config_dir(app).join("logs");
    fs::create_dir_all(&dir).ok();
    dir
}

fn log_file(app: &AppHandle) -> PathBuf {
    logs_dir(app).join("sync.log")
}

// В сборке rclone поставляется как ресурс приложения.
fn rclone_bin(app: &AppHandle) -> PathBuf {
    let name = if cfg!(windows) { "rclone.exe" } else { "rclone" };
    if let Ok(dir) = app.path().resource_dir() {
        let p = dir.join("binaries").join(name);
        if p.exists() {
            return p;
        }
        let p2 = dir.join(name);
        if p2.exists() {
            return p2;
        }
    }
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            let p = parent.join(name);
            if p.exists() {
                return p;
            }
        }
    }
    let dev = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("binaries")
        .join(name);
    if dev.exists() {
        return dev;
    }
    PathBuf::from(name)
}

fn now_str() -> String {
    chrono::Local::now().format("%Y-%m-%d %H:%M:%S").to_string()
}

// Вырезать ANSI-escape (цвет/стиль), напр. ESC[91m / ESC[0m. rclone иногда красит
// вывод даже без TTY, и эти коды лезли сырьём в UI/лог («[0m[91m…»). ESC (0x1b)
// никогда не встречается внутри UTF-8 (continuation/lead-байты >= 0x80), поэтому
// безопасно сканировать по байтам, удаляя только ASCII-последовательности CSI.
fn strip_ansi(s: &str) -> String {
    let b = s.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == 0x1b {
            i += 1;
            if i < b.len() && b[i] == b'[' {
                i += 1;
                // CSI завершается байтом 0x40..0x7E (буквой/символом)
                while i < b.len() {
                    let c = b[i];
                    i += 1;
                    if (0x40..=0x7e).contains(&c) {
                        break;
                    }
                }
            } else if i < b.len() {
                i += 1; // одиночный ESC + следующий байт
            }
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

// Последняя непустая строка вывода. Логируем/показываем ТОЛЬКО её, а не весь
// stderr rclone — он при ошибках авторизации может содержать фрагменты токена.
fn last_line(s: &str) -> String {
    strip_ansi(s)
        .lines()
        .rev()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or("ошибка синка")
        .to_string()
}

// Понятное пользователю сообщение по тексту ошибки rclone: отдельно ловим
// протухший/отозванный токен (нужен повторный вход) и отсутствие сети.
fn friendly_err(stderr: &str) -> String {
    let low = stderr.to_lowercase();
    if low.contains("401") || low.contains("unauthorized") || low.contains("authorizationrequired") {
        "Требуется повторный вход в Яндекс".into()
    } else if low.contains("uploadtrafficlimit") || low.contains("423") {
        "Яндекс временно ограничил загрузку файлов (суточный лимит). Файлы уйдут позже".into()
    } else if low.contains("no such host")
        || low.contains("dial tcp")
        || low.contains("connection refused")
        || low.contains("no route")
        || low.contains("timeout")
        || low.contains("network is unreachable")
    {
        "Нет подключения к интернету".into()
    } else if low.contains(".lck") || low.contains("max-lock") || low.contains("another instance") || low.contains("prior lock") {
        "Синхронизация уже идёт или остался замок от прерванного запуска. Подождите пару минут или перезапустите приложение".into()
    } else if low.contains("aborted") || low.contains("failed to bisync with") {
        // Общий крах bisync (N файловых ошибок). Даём человеку понятный текст вместо
        // сырой строки rclone с таймстампом (24-73). Реальная причина обычно —
        // недоступные файлы или содержимое за символическими ссылками (см. 24-51/24-47).
        "Синхронизация прервана из-за ошибок в файлах (возможно, недоступные файлы или содержимое за ссылками). Откройте журнал и проверьте папку".into()
    } else {
        last_line(stderr)
    }
}

// Признак «протух/отозван токен Яндекса» — по готовому дружелюбному тексту friendly_err.
// Используется, чтобы поднять в UI баннер «войти заново» вместо тихого фонового фейла (Fix B).
fn is_reauth_msg(m: &str) -> bool {
    m.contains("повторный вход в Яндекс")
}

// Вырезать секреты из текста ПЕРЕД записью в лог. OAuth-токены Яндекса начинаются
// с y0_/y1_. Сам rclone токен в stderr обычно не печатает, но это страховка: с ней
// можно безопасно логировать БОЛЬШЕ строк вывода, не боясь утечки (грабля №20).
fn scrub(input: &str) -> String {
    let stripped = strip_ansi(input);
    let s = stripped.as_str();
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while !rest.is_empty() {
        if rest.starts_with("y0_") || rest.starts_with("y1_") {
            out.push_str(&rest[..3]);
            out.push_str("[REDACTED]");
            let tail = &rest[3..];
            let end = tail
                .find(|c: char| !(c.is_ascii_alphanumeric() || c == '_' || c == '-' || c == '.'))
                .unwrap_or(tail.len());
            rest = &tail[end..];
        } else {
            let ch = rest.chars().next().unwrap();
            out.push(ch);
            rest = &rest[ch.len_utf8()..];
        }
    }
    out
}

// Распознать причину ошибки bisync машинным тегом — чтобы в логе сразу было видно,
// ЧТО именно случилось (а не общее «bisync aborted»). Теги из таксономии rclone.
fn classify_error(stderr: &str) -> &'static str {
    let low = stderr.to_lowercase();
    if low.contains("all files were changed")
        || low.contains("all files were deleted")
        || low.contains("safety abort")
    {
        "SAFETY_ABORT"
    } else if low.contains("empty prior")
        || low.contains("empty current")
        || low.contains("empty directory")
        || low.contains("cannot sync to an empty")
    {
        "EMPTY_LISTING"
    } else if low.contains("max-delete") || low.contains("too many deletes") {
        "MAX_DELETE"
    } else if low.contains("uploadtrafficlimit") || low.contains("423") {
        "QUOTA_423"
    } else if low.contains("401") || low.contains("unauthorized") || low.contains("authorizationrequired") {
        "AUTH_401"
    } else if low.contains("no such host")
        || low.contains("dial tcp")
        || low.contains("connection refused")
        || low.contains("no route")
        || low.contains("timeout")
        || low.contains("network is unreachable")
    {
        "NETWORK"
    } else if low.contains(".lck") || low.contains("max-lock") || low.contains("another instance") {
        "LOCK"
    } else if low.contains("couldn't")
        || low.contains("failed to copy")
        || low.contains("error reading")
        || low.contains("error writing")
    {
        "IO_FAILED"
    } else if low.contains("aborted") || low.contains("failed to bisync with") {
        "BISYNC_ABORTED"
    } else if low.contains("prior listing")
        || low.contains("cannot find prior")
        || low.contains("prior path")
        || low.contains("must run --resync")
    {
        // Совет bisync «нужен --resync» проверяем ПОСЛЕДНИМ: он лепится почти к любой
        // ошибке, реальная причина (квота/авторизация/сеть/IO) важнее в заголовке.
        "NEED_RESYNC"
    } else {
        "OTHER"
    }
}

// Существенные строки ошибки (ERROR/NOTICE/Critical/Fatal), очищенные от секретов
// и обрезанные. Заменяет логирование одной last_line — даёт реальную картину сбоя.
fn error_detail(stderr: &str) -> String {
    let lines: Vec<String> = stderr
        .lines()
        .map(str::trim)
        .filter(|l| {
            l.contains("ERROR")
                || l.contains("Error")
                || l.contains("NOTICE")
                || l.contains("Critical")
                || l.contains("critical")
                || l.contains("Fatal")
        })
        .map(scrub)
        .collect();
    let joined = if lines.is_empty() {
        scrub(&last_line(stderr))
    } else {
        lines.join(" | ")
    };
    if joined.chars().count() > 600 {
        joined.chars().take(600).collect::<String>() + "…"
    } else {
        joined
    }
}

// Нормализовать сообщение для телеметрии/дедупа last_ev: срезать ведущий таймстамп
// rclone "YYYY/MM/DD HH:MM:SS " (24-71). Без этого сырое сообщение уникально каждый
// прогон -> дедуп «слать только при смене состояния» пробивается (событие летит каждый
// цикл) и в /metrics не группируется. friendly_err уже даёт чистый текст для известных
// причин; это страховка для любых просочившихся сырых строк.
fn strip_ev_ts(m: &str) -> String {
    let b = m.as_bytes();
    if b.len() >= 20
        && b[4] == b'/'
        && b[7] == b'/'
        && b[10] == b' '
        && b[13] == b':'
        && b[16] == b':'
        && b[19] == b' '
        && b[0..4].iter().all(|c| c.is_ascii_digit())
        && b[5..7].iter().all(|c| c.is_ascii_digit())
    {
        m[20..].trim_start().to_string()
    } else {
        m.trim().to_string()
    }
}

// Компактная сводка по итогам синка из вывода rclone (-v): сколько передано/удалено/
// проверено. Возвращает None, если строк сводки нет (rclone их не напечатал).
fn summarize_stats(out: &str) -> Option<String> {
    let keys = ["Transferred:", "Checks:", "Deleted:", "Renamed:", "Errors:"];
    let mut parts = Vec::new();
    for line in out.lines() {
        let t = line.trim();
        for k in keys {
            if let Some(v) = t.strip_prefix(k) {
                let v = v.split(',').next().unwrap_or(v).trim();
                if !v.is_empty() {
                    parts.push(format!("{} {}", k.trim_end_matches(':').to_lowercase(), v));
                }
            }
        }
    }
    if parts.is_empty() {
        None
    } else {
        Some(parts.join(" | "))
    }
}

// Первая строка `rclone version` — чтобы в логе/диагностике было видно, какой
// движок у юзера (баги bisync сильно зависят от версии rclone).
fn rclone_version(app: &AppHandle) -> String {
    match run_rclone(app, &["version".to_string()]) {
        Ok(o) => String::from_utf8_lossy(&o.stdout)
            .lines()
            .next()
            .unwrap_or("rclone ?")
            .trim()
            .to_string(),
        Err(_) => "rclone ?".to_string(),
    }
}

// Есть ли в удалённой папке хоть один элемент (файл или папка). Нужно отличить
// «оба пусты → не трогать» от «в облаке есть файлы → надо скачать». rclone lsf
// дешевле ls: не рекурсивный обход, только первый уровень.
fn remote_has_files(app: &AppHandle, remote_path: &str) -> bool {
    match run_rclone(app, &["lsf".to_string(), remote_path.to_string()]) {
        Ok(o) if o.status.success() => !String::from_utf8_lossy(&o.stdout).trim().is_empty(),
        _ => false,
    }
}

// Есть ли в папке хоть один файл (рекурсивно). Нужно, чтобы отличить РЕАЛЬНО пустую
// папку от случая «базис снят на пустой, потом добавили файлы» — там bisync тоже
// кричит про пустой листинг, но локально файлы есть и их надо залить. Ранний выход.
fn dir_has_files(path: &str) -> bool {
    fn walk(p: &Path) -> bool {
        if let Ok(rd) = fs::read_dir(p) {
            for e in rd.flatten() {
                let pp = e.path();
                if pp.is_file() {
                    return true;
                }
                if pp.is_dir() && walk(&pp) {
                    return true;
                }
            }
        }
        false
    }
    walk(Path::new(path))
}

// Найти в папке символические ссылки/junction'ы, НЕ следуя по ним. rclone по
// умолчанию ссылки ПРОПУСКАЕТ — содержимое за ними молча не синкается (тикет
// T-07: «паки» сделаны симлинками → уезжали только обычные файлы). Поэтому
// честно предупреждаем юзера сразу при выборе папки. На Windows is_symlink()
// ловит и симлинки, и junction'ы (name-surrogate reparse points); облачные
// плейсхолдеры online-only файлов под него НЕ попадают — ложных срабатываний нет.
// Капы по обходу — чтобы не зависнуть на гигантской папке: важен факт «ссылки
// есть» + пара примеров, а не точный подсчёт.
fn scan_symlinks(root: &Path) -> (usize, Vec<String>) {
    const MAX_ENTRIES: usize = 50_000;
    const MAX_SAMPLES: usize = 3;
    let mut visited = 0usize;
    let mut found = 0usize;
    let mut samples: Vec<String> = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let rd = match fs::read_dir(&dir) {
            Ok(r) => r,
            Err(_) => continue,
        };
        for e in rd.flatten() {
            visited += 1;
            if visited > MAX_ENTRIES {
                return (found, samples);
            }
            let ft = match e.file_type() {
                Ok(t) => t,
                Err(_) => continue,
            };
            if ft.is_symlink() {
                found += 1;
                if samples.len() < MAX_SAMPLES {
                    samples.push(e.file_name().to_string_lossy().into_owned());
                }
            } else if ft.is_dir() {
                stack.push(e.path());
            }
        }
    }
    (found, samples)
}

// Фоновый скан выбранной папки на ссылки: результат кладём в AppState.links_warn
// (UI покажет при опросе) + строка в лог. Фоном, потому что обход большой папки
// может занять секунды — команды set_folder/setup блокировать нельзя.
fn scan_links_bg(app: &AppHandle) {
    let h = app.clone();
    std::thread::spawn(move || {
        let local = {
            h.state::<AppState>()
                .settings
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .local_path
                .clone()
        };
        let warn = if local.is_empty() {
            String::new()
        } else {
            let (n, samples) = scan_symlinks(Path::new(&local));
            if n == 0 {
                String::new()
            } else {
                let ex = samples.join(", ");
                append_log(
                    &h,
                    &format!("в папке найдены ссылки (симлинк/junction): {n} шт. ({ex}) — rclone их пропускает"),
                );
                format!(
                    "⚠ В папке есть ссылки на другие папки/файлы ({n} шт., напр.: {ex}). \
                     Их содержимое НЕ синхронизируется — выберите папку, где лежат сами файлы, а не ссылки."
                )
            }
        };
        *h.state::<AppState>()
            .links_warn
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = warn;
    });
}

// HTTPS POST формы через СИСТЕМНЫЙ curl (Schannel/OS TLS). ureq не годится:
// Яндекс на его rustls-отпечаток отдаёт HTML-страницу ошибки вместо JSON.
// curl же отдаёт чистый JSON — и напрямую, и при включённом VPN (проверено).
#[cfg(target_os = "macos")]
fn curl_bin() -> String {
    "/usr/bin/curl".to_string()
}

#[cfg(not(target_os = "macos"))]
fn curl_bin() -> String {
    if let Ok(root) = std::env::var("SystemRoot") {
        let p = format!(r"{root}\System32\curl.exe");
        if Path::new(&p).exists() {
            return p;
        }
    }
    "curl".to_string()
}

fn http_post_form(url: &str, fields: &[(&str, &str)]) -> Result<String, String> {
    let mut cmd = Command::new(curl_bin());
    cmd.args(["-s", "-S", "-m", "30", "-X", "POST", url]);
    for (k, v) in fields {
        cmd.arg("--data-urlencode").arg(format!("{k}={v}"));
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let out = cmd.output().map_err(|e| format!("curl запуск: {e}"))?;
    if out.stdout.is_empty() {
        return Err(format!(
            "curl: {}",
            last_line(&String::from_utf8_lossy(&out.stderr))
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).to_string())
}

// HTTPS GET через системный curl (та же причина, что и POST: OS-TLS, работает под VPN).
fn http_get(url: &str) -> Result<String, String> {
    let mut cmd = Command::new(curl_bin());
    cmd.args(["-s", "-S", "-L", "-m", "15", url]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let out = cmd.output().map_err(|e| format!("curl запуск: {e}"))?;
    if !out.status.success() || out.stdout.is_empty() {
        return Err(last_line(&String::from_utf8_lossy(&out.stderr)));
    }
    Ok(String::from_utf8_lossy(&out.stdout).to_string())
}

// Запуск rclone всегда СКРЫТО (без мелькающей консоли — урок прототипа).
// К Яндексу идём напрямую — он доступен и при включённом VPN (проверено).
fn run_rclone(app: &AppHandle, args: &[String]) -> Result<std::process::Output, String> {
    let bin = rclone_bin(app);
    let conf = rclone_conf(app);
    let mut cmd = Command::new(&bin);
    cmd.arg("--config").arg(&conf);
    cmd.args(args);
    #[cfg(target_os = "macos")]
    {
        let cache = config_dir(app).join("rclone-cache");
        cmd.arg("--cache-dir").arg(&cache);
        if args.first().is_some_and(|arg| arg == "bisync") {
            cmd.arg("--workdir").arg(cache.join("bisync"));
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd.output()
        .map_err(|e| format!("не удалось запустить rclone: {e}"))
}

// Рабочая папка bisync (где rclone держит листинги-базис и лок-файл .lck). По
// умолчанию = %LOCALAPPDATA%\rclone\bisync (cache-dir мы не переопределяем).
#[cfg(windows)]
fn bisync_workdir() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA").map(|l| PathBuf::from(l).join("rclone").join("bisync"))
}

// Снести ПРОТУХШИЙ лок-файл (.lck) от прерванного запуска. Удаляем ТОЛЬКО наши
// замки (имя содержит REMOTE_SUBDIR) и ТОЛЬКО .lck — листинги-базис (.lst) НЕ
// трогаем (их потеря = лишний деструктивный --resync). Если живой процесс ещё
// держит файл, Windows не даст его удалить — remove_file просто вернёт ошибку,
// порчи нет. Возвращает, сколько замков снято.
#[cfg(windows)]
fn clear_stale_locks(app: &AppHandle) -> usize {
    let remote_path = {
        app.state::<AppState>()
            .settings
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remote_path
            .clone()
    };
    let is_full_disk = remote_path == format!("{REMOTE_NAME}:");
    let mut n = 0;
    if let Some(dir) = bisync_workdir() {
        if let Ok(rd) = fs::read_dir(&dir) {
            for e in rd.flatten() {
                let p = e.path();
                let name = p.file_name().and_then(|x| x.to_str()).unwrap_or("");
                let is_our_lock = name.ends_with(".lck") && if is_full_disk {
                    name.contains(REMOTE_NAME) && !name.contains(REMOTE_SUBDIR)
                } else {
                    name.contains(REMOTE_SUBDIR)
                };
                if is_our_lock && fs::remove_file(&p).is_ok() {
                    n += 1;
                }
            }
        }
    }
    if n > 0 {
        append_log(app, &format!("снято протухших замков bisync: {n}"));
    }
    n
}

// Убить ОСИРОТЕВШИЙ наш rclone (остался жить после некорректного завершения
// приложения mid-синк и держит замок). Бьём ТОЛЬКО свой процесс — по сегменту
// пути конфига (identifier ru.stereosam.disksync) в командной строке; чужой
// rclone пользователя не трогаем. Best-effort, тихо.
#[cfg(windows)]
fn kill_orphan_rclone(app: &AppHandle) {
    #[cfg(windows)]
    {
        let ps = "Get-CimInstance Win32_Process -Filter \"Name='rclone.exe'\" | \
                  Where-Object { $_.CommandLine -like '*ru.stereosam.disksync*' } | \
                  ForEach-Object { Stop-Process -Id $_.ProcessId -Force -ErrorAction SilentlyContinue }";
        let mut cmd = Command::new("powershell");
        cmd.args(["-NoProfile", "-NonInteractive", "-Command", ps]);
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        if cmd.output().is_ok() {
            append_log(app, "очистка осиротевших rclone выполнена");
        }
    }
}

// ---------- настройки ----------

fn load_settings(app: &AppHandle) -> Settings {
    if let Ok(s) = fs::read_to_string(settings_file(app)) {
        if let Ok(mut parsed) = serde_json::from_str::<Settings>(&s) {
            // Миграция с одиночной папки: если folders пуст, но старый local_path задан
            // — переносим его в folders[0], чтобы движок работал единообразно по списку.
            if parsed.folders.is_empty() && !parsed.local_path.is_empty() {
                parsed.folders.push(FolderCfg {
                    local: parsed.local_path.clone(),
                    remote: parsed.remote_path.clone(),
                    initialized: parsed.initialized,
                    upload_only: false,
                });
            }
            return parsed;
        }
    }
    Settings::default()
}

// Синхронизировать легаси-поля (local_path/remote_path/initialized) с folders[0].
// Их читают clear_stale_locks (детект full_disk по remote_path) и scan_links_bg.
fn mirror_primary(s: &mut Settings) {
    if let Some(f) = s.folders.first() {
        s.local_path = f.local.clone();
        s.remote_path = f.remote.clone();
        s.initialized = f.initialized;
    } else {
        s.local_path.clear();
        s.remote_path.clear();
        s.initialized = false;
    }
}

fn save_settings(app: &AppHandle, s: &Settings) {
    // Молчащая потеря настроек опасна: пропадёт initialized:true -> лишний
    // деструктивный --resync при следующем старте. Поэтому логируем сбой записи.
    match serde_json::to_string_pretty(s) {
        Ok(json) => {
            if let Err(e) = fs::write(settings_file(app), json) {
                append_log(app, &format!("save_settings ERROR: {e}"));
            }
        }
        Err(e) => append_log(app, &format!("save_settings serialize ERROR: {e}")),
    }
}

fn is_authed(app: &AppHandle) -> bool {
    if let Ok(s) = fs::read_to_string(rclone_conf(app)) {
        return s.contains(&format!("[{REMOTE_NAME}]")) && s.contains("token");
    }
    false
}

// ---------- Pro-лицензия (офлайн-проверка ed25519) ----------

// Публичный ключ проверки лицензий (ed25519, 32 байта hex). Приватный — у бота.
// Отдельный от ключа апдейтера (изоляция: компрометация одного не трогает другой).
const LICENSE_PUBKEY_HEX: &str = "4eb1f874fcb4cb633e42087e22101e2e837c8a1f88040449414fc80dbab52ee3";

// Грейс офлайн-кэша лицензии: без связи с сервером права держатся 7 дней (индустри-стандарт),
// потом гаснут до free (нужно снова достучаться до /license). Подпись не даёт подделать кэш.
const LICENSE_GRACE_SECS: i64 = 7 * 24 * 3600;

// Лицензия — ответ сервера /license, подписанный ed25519. Токен (в настройках) = стабильный
// идентификатор человека; сервер по нему отдаёт актуальные права (план меняется без ре-пейста).
#[derive(Serialize, Deserialize, Clone, Default)]
struct LicensePayload {
    #[serde(default)]
    plan: String, // "free" | "channel" | "pro" | "ultimate"
    #[serde(default = "one")]
    max_folders: u32, // free=1, channel=2, pro/ultimate=∞ (9999)
    #[serde(default)]
    pro: bool, // доступны ли Pro-фичи (весь диск, быстрый синк, симлинки, ...)
    #[serde(default)]
    until: i64, // срок подписки (unix-сек), 0 = бессрочно
    #[serde(default)]
    issued: i64,
}
fn one() -> u32 {
    1
}

fn hex32(h: &str) -> Option<[u8; 32]> {
    if h.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    for i in 0..32 {
        out[i] = u8::from_str_radix(&h[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(out)
}

// Проверить подписанную лицензию (base64url payload + base64url sig) вшитым pubkey.
fn verify_signed(license_b64: &str, sig_b64: &str) -> Option<LicensePayload> {
    use base64::engine::general_purpose::URL_SAFE_NO_PAD;
    use base64::Engine as _;
    use ed25519_dalek::{Signature, Verifier, VerifyingKey};

    let payload_bytes = URL_SAFE_NO_PAD.decode(license_b64.trim()).ok()?;
    let sig_bytes = URL_SAFE_NO_PAD.decode(sig_b64.trim()).ok()?;
    let vk = VerifyingKey::from_bytes(&hex32(LICENSE_PUBKEY_HEX)?).ok()?;
    let sig = Signature::from_slice(&sig_bytes).ok()?;
    vk.verify(&payload_bytes, &sig).ok()?;
    serde_json::from_slice(&payload_bytes).ok()
}

// Стянуть свежую лицензию с сервера по токену и закэшировать (с проверкой подписи).
// Тихо; при офлайне/ошибке — оставляем прошлый кэш (грейс).
fn fetch_license(app: &AppHandle) {
    let (token, device) = {
        let state = app.state::<AppState>();
        let s = state.settings.lock().unwrap_or_else(|e| e.into_inner());
        (s.token.clone(), s.device_id.clone())
    };
    if token.is_empty() {
        return;
    }
    let url = format!("https://disksync.stereosam.ru/license?token={token}&device={device}");
    let body = match http_get(&url) {
        Ok(b) => b,
        Err(_) => return,
    };
    let v: serde_json::Value = match serde_json::from_str(&body) {
        Ok(v) => v,
        Err(_) => return,
    };
    let lic = v.get("license").and_then(|x| x.as_str()).unwrap_or("");
    let sig = v.get("sig").and_then(|x| x.as_str()).unwrap_or("");
    if lic.is_empty() || verify_signed(lic, sig).is_none() {
        return; // не кэшируем нечитаемое/неподписанное
    }
    let state = app.state::<AppState>();
    let mut s = state.settings.lock().unwrap_or_else(|e| e.into_inner());
    s.lic_cache = lic.to_string();
    s.lic_sig = sig.to_string();
    s.lic_at = chrono::Utc::now().timestamp();
    save_settings(app, &s);
}

// Текущие права из кэша: подпись валидна + в пределах грейса + не просрочена. Иначе free.
fn current_entitlement(app: &AppHandle) -> Option<LicensePayload> {
    let (lic, sig, at) = {
        let state = app.state::<AppState>();
        let s = state.settings.lock().unwrap_or_else(|e| e.into_inner());
        (s.lic_cache.clone(), s.lic_sig.clone(), s.lic_at)
    };
    if lic.is_empty() {
        return None;
    }
    let p = verify_signed(&lic, &sig)?;
    let now = chrono::Utc::now().timestamp();
    if at != 0 && now > at + LICENSE_GRACE_SECS {
        return None; // грейс истёк — нужна связь с сервером
    }
    if p.until != 0 && now > p.until {
        return None; // подписка истекла
    }
    Some(p)
}

fn is_pro(app: &AppHandle) -> bool {
    current_entitlement(app).map(|e| e.pro).unwrap_or(false)
}

// Лимит папок по текущему тарифу: free=1, channel=2, pro=∞. Нет прав -> 1.
fn max_folders(app: &AppHandle) -> u32 {
    current_entitlement(app).map(|e| e.max_folders).unwrap_or(1)
}

// ---------- синк ----------

fn append_log(app: &AppHandle, line: &str) {
    use std::io::Write;
    let path = log_file(app);
    // Простая ротация: лог не должен расти бесконечно (синк раз/мин годами).
    if let Ok(meta) = fs::metadata(&path) {
        if meta.len() > 1_000_000 {
            let _ = fs::write(&path, "");
        }
    }
    if let Ok(mut f) = fs::OpenOptions::new().create(true).append(true).open(&path) {
        writeln!(f, "[{}] {}", now_str(), line).ok();
    }
}

// Русское склонение «N файл/файла/файлов» для строки статуса.
fn plural_files_ru(n: u32) -> String {
    let (m10, m100) = (n % 10, n % 100);
    let w = if m10 == 1 && m100 != 11 {
        "файл"
    } else if (2..=4).contains(&m10) && !(10..20).contains(&m100) {
        "файла"
    } else {
        "файлов"
    };
    format!("{n} {w}")
}

// Сколько ФАЙЛОВ передал rclone (для строки статуса). В сводке -v две строки
// «Transferred:»: байтовая («1.2 MiB / …») и файловая («73 / 73, …»). Берём файловую
// — у неё сразу после числа идёт «/» без единицы измерения.
fn transferred_files(stderr: &str) -> u32 {
    for line in stderr.lines() {
        if let Some(rest) = line.trim().strip_prefix("Transferred:") {
            let r = rest.trim_start();
            let head: String = r.chars().take_while(|c| c.is_ascii_digit()).collect();
            if !head.is_empty() && r[head.len()..].trim_start().starts_with('/') {
                if let Ok(n) = head.parse::<u32>() {
                    return n;
                }
            }
        }
    }
    0
}

// Пометить пару folders[idx] как инициализированную (первый --resync сделан) + зеркало.
fn mark_initialized(app: &AppHandle, idx: usize) {
    let state = app.state::<AppState>();
    let mut s = state.settings.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(f) = s.folders.get_mut(idx) {
        f.initialized = true;
    }
    mirror_primary(&mut s);
    save_settings(app, &s);
}

// «Архив»-режим (upload_only): rclone copy ПК→облако. copy ЗАЛИВАЕТ новое/изменённое и
// НИКОГДА не удаляет на приёмнике — значит удаление/перемещение файла на ПК не сносит его
// в облаке. Юзер может чистить диск, облако остаётся полным (24-87, тикет T-13).
// Односторонний: облако→ПК не тянется (это осознанный выбор режима, показываем в UI).
fn sync_pair_upload(app: &AppHandle, idx: usize, local: &str, remote: &str, follow: bool) -> SyncStatus {
    let mut args: Vec<String> = vec![
        "copy".into(),
        local.to_string(),
        remote.to_string(),
        "--create-empty-src-dirs".into(),
        "-v".into(),
    ];
    if follow {
        args.push("--copy-links".into()); // содержимое за симлинками, как в зеркале
    }
    append_log(app, &format!("--- upload start [{local}] → {remote} (архив) ---"));
    let out = match run_rclone(app, &args) {
        Ok(o) => o,
        Err(e) => {
            append_log(app, &format!("ERROR spawn (upload): {e}"));
            return SyncStatus { ok: false, message: e, time: now_str() };
        }
    };
    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    if out.status.success() {
        if !initialized_at(app, idx) {
            mark_initialized(app, idx); // чтобы UI не висел на «первой синхронизации»
        }
        let stats = summarize_stats(&stderr).map(|s| format!(" [{s}]")).unwrap_or_default();
        append_log(app, &format!("--- upload done OK (exit 0){stats} ---"));
        let files = transferred_files(&stderr);
        let message = if files > 0 {
            format!("Выгружено · {}", plural_files_ru(files))
        } else {
            "Выгружено (архив)".to_string()
        };
        return SyncStatus { ok: true, message, time: now_str() };
    }
    append_log(app, &format!("upload FAILED [reason={}, exit={}]: {}", classify_error(&stderr), out.status.code().unwrap_or(-1), error_detail(&stderr)));
    SyncStatus { ok: false, message: friendly_err(&stderr), time: now_str() }
}

// Прочитать флаг initialized папки idx (для upload-ветки, без дубля лока в sync_pair).
fn initialized_at(app: &AppHandle, idx: usize) -> bool {
    let state = app.state::<AppState>();
    let s = state.settings.lock().unwrap_or_else(|e| e.into_inner());
    s.folders.get(idx).map(|f| f.initialized).unwrap_or(false)
}

// Синк ОДНОЙ пары папка↔облако (folders[idx]). Edge-логика прежняя:
// mkdir / пустой листинг (3 случая) / safety-abort / lock / need-resync.
fn sync_pair(app: &AppHandle, idx: usize) -> SyncStatus {
    let state = app.state::<AppState>();
    let (local, remote, initialized, follow, upload_only) = {
        let s = state.settings.lock().unwrap_or_else(|e| e.into_inner());
        match s.folders.get(idx) {
            Some(f) => (f.local.clone(), f.remote.clone(), f.initialized, s.follow_links, f.upload_only),
            None => return SyncStatus { ok: false, message: "Папка не найдена".into(), time: now_str() },
        }
    };
    if local.is_empty() || remote.is_empty() {
        return SyncStatus { ok: false, message: "Папка не выбрана".into(), time: now_str() };
    }

    #[cfg(target_os = "macos")]
    if !Path::new(&local).is_dir() {
        let message = format!("Локальная папка недоступна: {local}");
        append_log(app, &message);
        return SyncStatus { ok: false, message, time: now_str() };
    }

    // «Архив» (upload_only): только заливаем ПК→облако, НИЧЕГО не удаляем в облаке.
    // Удаление/перемещение файла на ПК не трогает облако — юзер освобождает место на диске (24-87).
    if upload_only {
        return sync_pair_upload(app, idx, &local, &remote, follow);
    }

    // Первый запуск: создать удалённую папку — иначе bisync --resync падает
    // с "directory not found". Для full_disk (remote = "ydisk:") корень есть — пропускаем.
    if !initialized && !remote.ends_with(':') {
        append_log(app, &format!("mkdir remote: {remote}"));
        match run_rclone(app, &["mkdir".to_string(), remote.clone()]) {
            Ok(o) if !o.status.success() => append_log(
                app,
                &format!("mkdir warn: {}", last_line(&String::from_utf8_lossy(&o.stderr))),
            ),
            Err(e) => append_log(app, &format!("mkdir spawn ERROR: {e}")),
            _ => {}
        }
    }

    let mut args: Vec<String> = vec![
        "bisync".into(),
        local.clone(),
        remote.clone(),
        "--resilient".into(),
        "--conflict-resolve".into(),
        "newer".into(),
        "--max-lock".into(),
        "2m".into(),
        "-v".into(),
    ];
    if !initialized {
        args.push("--resync".into());
    }
    if follow {
        // Синкать содержимое за симлинками + ЛОКАЛЬНАЯ корзина-страховка: на ПК rclone удаляет
        // мимо корзины Windows (навсегда), поэтому удаления/перезаписи уводим в локальный trash.
        // Облачные удаления НЕ перехватываем — rclone по умолчанию кладёт их в родную Корзину
        // Яндекса (авто-чистка 30 дней), наша папка .trash на Диске только копила бы мусор.
        args.push("--copy-links".into());
        let trash = config_dir(app).join("trash");
        let _ = fs::create_dir_all(&trash);
        args.push("--backup-dir1".into());
        args.push(trash.to_string_lossy().to_string());
        // Стоп-кран: если bisync собрался удалить >25% файлов (напр. цель симлинка стала
        // недоступна → «всё удалено») — аборт, ничего не трётся. Строже дефолтных 50%.
        args.push("--max-delete".into());
        args.push("25".into());
        // Корзина не должна пухнуть бесконечно: чистим то, что старше 30 дней.
        prune_trash(app);
    }

    append_log(app, &format!("--- sync start [{local}] ---"));
    let out = match run_rclone(app, &args) {
        Ok(o) => o,
        Err(e) => {
            append_log(app, &format!("ERROR spawn: {e}"));
            return SyncStatus { ok: false, message: e, time: now_str() };
        }
    };

    let stderr = String::from_utf8_lossy(&out.stderr).to_string();
    if out.status.success() {
        if !initialized {
            mark_initialized(app, idx);
        }
        let stats = summarize_stats(&stderr).map(|s| format!(" [{s}]")).unwrap_or_default();
        append_log(app, &format!("--- sync done OK (exit 0){stats} ---"));
        let files = transferred_files(&stderr);
        let message = if files > 0 {
            format!("Синхронизировано · {}", plural_files_ru(files))
        } else {
            "Синхронизировано".to_string()
        };
        return SyncStatus { ok: true, message, time: now_str() };
    }

    // Пустой листинг: (а) оба пусты; (б) локально есть -> resync вверх; (в) в облаке есть -> resync вниз.
    let empty_listing = stderr.contains("empty prior")
        || stderr.contains("empty current")
        || stderr.contains("empty directory")
        || stderr.contains("Cannot sync to an empty");
    if empty_listing {
        let has_local = dir_has_files(&local);
        let has_remote = if !has_local { remote_has_files(app, &remote) } else { false };
        if !has_local && !has_remote {
            append_log(app, "bisync: папка пуста — синкать нечего");
            return SyncStatus { ok: true, message: "Синхронизировано".into(), time: now_str() };
        }
        let reason = if has_local {
            "пустой базис, локально есть файлы -> --resync (заливаю вверх)"
        } else {
            "пустой базис, в облаке есть файлы -> --resync (скачиваю вниз)"
        };
        append_log(app, &format!("bisync: {reason}"));
        let mut rargs = args.clone();
        if !rargs.iter().any(|a| a == "--resync") {
            rargs.push("--resync".into());
        }
        return match run_rclone(app, &rargs) {
            Ok(o2) if o2.status.success() => {
                mark_initialized(app, idx);
                let e2 = String::from_utf8_lossy(&o2.stderr);
                let stats = summarize_stats(&e2).map(|s| format!(" [{s}]")).unwrap_or_default();
                append_log(app, &format!("--- sync done OK (--resync базис){stats} ---"));
                SyncStatus { ok: true, message: "Синхронизировано".into(), time: now_str() }
            }
            Ok(o2) => {
                let e2 = String::from_utf8_lossy(&o2.stderr).to_string();
                append_log(app, &format!("базис --resync FAILED [reason={}, exit={}]: {}", classify_error(&e2), o2.status.code().unwrap_or(-1), error_detail(&e2)));
                SyncStatus { ok: false, message: friendly_err(&e2), time: now_str() }
            }
            Err(e) => {
                append_log(app, &format!("базис --resync spawn ERROR: {e}"));
                SyncStatus { ok: false, message: e, time: now_str() }
            }
        };
    }

    // Safety abort (изменились/удалились ВСЕ файлы) -> повтор с --force только на этот случай.
    let safety_abort = stderr.contains("all files were changed")
        || stderr.contains("all files were deleted")
        || stderr.contains("Safety abort");
    #[cfg(target_os = "macos")]
    if safety_abort {
        let message = "Синхронизация остановлена из-за массового изменения файлов.";
        append_log(app, message);
        return SyncStatus { ok: false, message: message.into(), time: now_str() };
    }
    #[cfg(not(target_os = "macos"))]
    if safety_abort {
        append_log(app, &format!("bisync: SAFETY_ABORT, exit={} -> повтор с --force", out.status.code().unwrap_or(-1)));
        let mut fargs = args.clone();
        fargs.push("--force".into());
        return match run_rclone(app, &fargs) {
            Ok(o2) if o2.status.success() => {
                if !initialized {
                    mark_initialized(app, idx);
                }
                let e2 = String::from_utf8_lossy(&o2.stderr);
                let stats = summarize_stats(&e2).map(|s| format!(" [{s}]")).unwrap_or_default();
                append_log(app, &format!("--- sync done OK (--force){stats} ---"));
                SyncStatus { ok: true, message: "Синхронизировано".into(), time: now_str() }
            }
            Ok(o2) => {
                let e2 = String::from_utf8_lossy(&o2.stderr).to_string();
                append_log(app, &format!("force FAILED [reason={}, exit={}]: {}", classify_error(&e2), o2.status.code().unwrap_or(-1), error_detail(&e2)));
                SyncStatus { ok: false, message: friendly_err(&e2), time: now_str() }
            }
            Err(e) => {
                append_log(app, &format!("force spawn ERROR: {e}"));
                SyncStatus { ok: false, message: e, time: now_str() }
            }
        };
    }

    // Занят/протух замок -> снять наш осиротевший rclone + .lck, повтор 1 раз.
    #[cfg(target_os = "macos")]
    if classify_error(&stderr) == "LOCK" {
        let message = "Предыдущая синхронизация ещё держит блокировку. Повторите позже.";
        append_log(app, message);
        return SyncStatus { ok: false, message: message.into(), time: now_str() };
    }
    #[cfg(windows)]
    if classify_error(&stderr) == "LOCK" {
        append_log(app, &format!("bisync LOCK, exit={} -> очистка замка и повтор", out.status.code().unwrap_or(-1)));
        kill_orphan_rclone(app);
        clear_stale_locks(app);
        std::thread::sleep(Duration::from_millis(600));
        return match run_rclone(app, &args) {
            Ok(o2) if o2.status.success() => {
                if !initialized {
                    mark_initialized(app, idx);
                }
                let e2 = String::from_utf8_lossy(&o2.stderr);
                let stats = summarize_stats(&e2).map(|s| format!(" [{s}]")).unwrap_or_default();
                append_log(app, &format!("--- sync done OK (после очистки замка){stats} ---"));
                SyncStatus { ok: true, message: "Синхронизировано".into(), time: now_str() }
            }
            Ok(o2) => {
                let e2 = String::from_utf8_lossy(&o2.stderr).to_string();
                append_log(app, &format!("LOCK retry FAILED [reason={}, exit={}]: {}", classify_error(&e2), o2.status.code().unwrap_or(-1), error_detail(&e2)));
                SyncStatus { ok: false, message: friendly_err(&e2), time: now_str() }
            }
            Err(e) => {
                append_log(app, &format!("LOCK retry spawn ERROR: {e}"));
                SyncStatus { ok: false, message: e, time: now_str() }
            }
        };
    }

    // --resync деструктивен -> ТОЛЬКО когда rclone сам сообщил про отсутствие базиса.
    let needs_resync = !args.iter().any(|a| a == "--resync")
        && (stderr.contains("--resync")
            || stderr.contains("prior listing")
            || stderr.contains("prior Path")
            || stderr.contains("cannot find prior"));
    if !needs_resync {
        append_log(app, &format!("bisync FAILED [reason={}, exit={}]: {}", classify_error(&stderr), out.status.code().unwrap_or(-1), error_detail(&stderr)));
        return SyncStatus { ok: false, message: friendly_err(&stderr), time: now_str() };
    }
    append_log(app, &format!("bisync NEED_RESYNC -> --resync, exit={}: {}", out.status.code().unwrap_or(-1), error_detail(&stderr)));
    let mut rargs = args.clone();
    rargs.push("--resync".into());
    match run_rclone(app, &rargs) {
        Ok(o2) if o2.status.success() => {
            mark_initialized(app, idx);
            let e2 = String::from_utf8_lossy(&o2.stderr);
            let stats = summarize_stats(&e2).map(|s| format!(" [{s}]")).unwrap_or_default();
            append_log(app, &format!("--- recover done OK (exit 0){stats} ---"));
            SyncStatus { ok: true, message: "Синхронизировано".into(), time: now_str() }
        }
        Ok(o2) => {
            let e2 = String::from_utf8_lossy(&o2.stderr).to_string();
            append_log(app, &format!("recover FAILED [reason={}, exit={}]: {}", classify_error(&e2), o2.status.code().unwrap_or(-1), error_detail(&e2)));
            SyncStatus { ok: false, message: friendly_err(&e2), time: now_str() }
        }
        Err(e) => {
            append_log(app, &format!("recover spawn ERROR: {e}"));
            SyncStatus { ok: false, message: e, time: now_str() }
        }
    }
}

// Свести статусы папок в один общий (для бейджа и state.last).
fn aggregate_status(statuses: &[SyncStatus]) -> SyncStatus {
    let time = now_str();
    if statuses.is_empty() {
        return SyncStatus { ok: false, message: "Папка не выбрана".into(), time };
    }
    if statuses.len() == 1 {
        return statuses[0].clone();
    }
    let n = statuses.len();
    if statuses.iter().all(|s| s.ok) {
        SyncStatus { ok: true, message: format!("Синхронизировано · {n} папок"), time }
    } else {
        let fails = statuses.iter().filter(|s| !s.ok).count();
        let first = statuses.iter().find(|s| !s.ok).map(|s| s.message.clone()).unwrap_or_default();
        SyncStatus { ok: false, message: format!("Ошибка в {fails} из {n}: {first}"), time }
    }
}

// Ядро синка: прогнать ВСЕ папки по очереди. Guard от наложения — на весь батч.
fn do_sync(app: &AppHandle) -> SyncStatus {
    let state = app.state::<AppState>();
    {
        let mut syncing = state.syncing.lock().unwrap_or_else(|e| e.into_inner());
        if *syncing {
            return state.last.lock().unwrap_or_else(|e| e.into_inner()).clone();
        }
        *syncing = true;
    }

    let n = { state.settings.lock().unwrap_or_else(|e| e.into_inner()).folders.len() };
    let result = if n == 0 {
        SyncStatus { ok: false, message: "Папка не выбрана".into(), time: now_str() }
    } else if !is_authed(app) {
        SyncStatus { ok: false, message: "Нет входа в Яндекс".into(), time: now_str() }
    } else {
        let mut statuses = Vec::with_capacity(n);
        for idx in 0..n {
            statuses.push(sync_pair(app, idx));
        }
        *state.folder_status.lock().unwrap_or_else(|e| e.into_inner()) = statuses.clone();
        aggregate_status(&statuses)
    };

    *state.last.lock().unwrap_or_else(|e| e.into_inner()) = result.clone();
    *state.syncing.lock().unwrap_or_else(|e| e.into_inner()) = false;
    refresh_cloud(app);
    // Событие синка — ТОЛЬКО при смене состояния (ok<->fail / другой текст), иначе флуд (Pro=5с).
    if n > 0 && is_authed(app) {
        // Счётчик подряд неуспешных синков -> backoff в фоновом цикле (24-74).
        {
            let mut cf = state.consec_fail.lock().unwrap_or_else(|e| e.into_inner());
            *cf = if result.ok { 0 } else { cf.saturating_add(1) };
        }
        let action = if result.ok { "sync_ok" } else { "sync_fail" };
        // Сообщение для телеметрии/дедупа — без таймстампа (24-71), иначе дедуп пробит.
        let ev_msg = strip_ev_ts(&result.message);
        let cur_ev = (action.to_string(), ev_msg.clone());
        let changed = {
            let mut le = state.last_ev.lock().unwrap_or_else(|e| e.into_inner());
            if *le != cur_ev {
                *le = cur_ev;
                true
            } else {
                false
            }
        };
        if changed {
            send_ev(app, action, serde_json::json!({ "msg": ev_msg, "folders": n }));
        }
    }
    result
}

#[derive(Clone, Default, Deserialize)]
struct CloudProfile {
    #[serde(rename = "used_space")]
    used: Option<u64>,
    #[serde(rename = "total_space")]
    total: Option<u64>,
    #[serde(default)]
    user: CloudUser,
}

#[derive(Clone, Default, Deserialize)]
struct CloudUser {
    display_name: Option<String>,
    login: Option<String>,
}

fn yandex_access_token(config: &str) -> Option<String> {
    let section = config.lines()
        .skip_while(|line| line.trim() != "[ydisk]")
        .skip(1)
        .take_while(|line| !line.trim_start().starts_with('['))
        .filter_map(|line| line.split_once('='))
        .map(|(key, value)| (key.trim(), value.trim()));
    if !section.clone().any(|(key, value)| key == "type" && value == "yandex") {
        return None;
    }
    let value = section.filter_map(|(key, value)| (key == "token").then_some(value)).next()?;
    let json: serde_json::Value = serde_json::from_str(value).ok()?;
    let token = json.get("access_token")?.as_str()?;
    if token.is_empty() || token.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return None;
    }
    Some(token.to_owned())
}

fn yandex_profile(token: &str) -> Option<CloudProfile> {
    use std::process::Stdio;

    let mut cmd = Command::new(curl_bin());
    cmd.args([
        "-fsS", "--max-time", "8", "--header", "@-",
        "https://cloud-api.yandex.net/v1/disk/?fields=used_space,total_space,user.display_name,user.login",
    ]).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = cmd.spawn().ok()?;
    // Передаём токен через stdin, чтобы его не было в аргументах процесса.
    let sent = writeln!(child.stdin.take()?, "Authorization: OAuth {token}").is_ok();
    let out = child.wait_with_output().ok()?;
    if !sent || !out.status.success() {
        return None;
    }
    serde_json::from_slice(&out.stdout).ok()
}

// Сеть используется при входе, старте и после синхронизации, вне app_view.
fn refresh_cloud(app: &AppHandle) {
    if !is_authed(app) {
        return;
    }
    let config_path = rclone_conf(app);
    let Ok(config) = fs::read_to_string(&config_path) else { return };
    let token = yandex_access_token(&config);
    let profile = token.as_deref().and_then(yandex_profile).or_else(|| {
        let out = run_rclone(app, &["about".into(), format!("{REMOTE_NAME}:"), "--json".into()]).ok()?;
        if !out.status.success() {
            return None;
        }
        let v: serde_json::Value = serde_json::from_slice(&out.stdout).ok()?;
        Some(CloudProfile {
            used: v.get("used").and_then(|x| x.as_u64()),
            total: v.get("total").and_then(|x| x.as_u64()),
            user: CloudUser::default(),
        })
    });
    let Some(mut profile) = profile else { return };
    let state = app.state::<AppState>();
    let mut cached = state.cloud.lock().unwrap_or_else(|e| e.into_inner());
    // Старый запрос не должен заполнить профиль после выхода или смены аккаунта.
    if !fs::read_to_string(&config_path).is_ok_and(|current| current == config) {
        return;
    }
    if profile.user.login.is_none() && profile.user.display_name.is_none() {
        profile.user = cached.user.clone();
    }
    *cached = profile;
}

// ---------- команды ----------

#[tauri::command]
fn app_view(app: AppHandle) -> AppView {
    let state = app.state::<AppState>();
    let s = state.settings.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let last = state.last.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let syncing = *state.syncing.lock().unwrap_or_else(|e| e.into_inner());
    let autostart = app.autolaunch().is_enabled().unwrap_or(false);
    let links_warn = state
        .links_warn
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let lic = current_entitlement(&app);
    let cloud = state.cloud.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let quota = cloud.used.zip(cloud.total);
    let cloud_pct = quota.filter(|&(_, total)| total > 0).map_or(0, |(used, total)| {
        ((used as f64 / total as f64) * 100.0).round().clamp(0.0, 100.0) as u8
    });
    // Список папок + статус каждой (по индексу из folder_status).
    let fstatus = state.folder_status.lock().unwrap_or_else(|e| e.into_inner()).clone();
    let folders: Vec<FolderView> = s
        .folders
        .iter()
        .enumerate()
        .map(|(i, f)| {
            let st = fstatus.get(i);
            FolderView {
                local: f.local.clone(),
                remote: f.remote.clone(),
                initialized: f.initialized,
                upload_only: f.upload_only,
                ok: st.map(|s| s.ok).unwrap_or(false),
                message: st
                    .map(|s| s.message.clone())
                    .unwrap_or_else(|| "Ожидание синхронизации".to_string()),
                time: st.map(|s| s.time.clone()).unwrap_or_default(),
            }
        })
        .collect();
    // Вычислить ДО литерала: иначе лок-гвард живёт до конца блока, а state дропается раньше (E0597).
    let show_founder_flag = *state.show_founder.lock().unwrap_or_else(|e| e.into_inner());
    // Fix B: протух токен -> баннер входа. Fix C: первый полный синк «весь Диск» (ещё не initialized) идёт прямо сейчас.
    let needs_reauth = !last.ok && is_reauth_msg(&last.message);
    let first_full_sync =
        syncing && s.sync_mode == "full_disk" && folders.iter().any(|f| !f.initialized);
    AppView {
        authed: is_authed(&app),
        configured: !s.folders.is_empty(),
        local_path: s.local_path,
        autostart,
        paused: s.paused,
        syncing,
        last,
        sync_mode: s.sync_mode,
        links_warn,
        version: env!("CARGO_PKG_VERSION").to_string(),
        cloud_display_name: cloud.user.display_name.unwrap_or_default(),
        cloud_login: cloud.user.login.unwrap_or_default(),
        cloud_used: cloud.used.map(bytes_to_human).unwrap_or_default(),
        cloud_total: quota.map(|(_, total)| bytes_to_human(total)).unwrap_or_default(),
        cloud_free: quota.map(|(used, total)| bytes_to_human(total.saturating_sub(used))).unwrap_or_default(),
        cloud_pct,
        folders,
        pro: lic.as_ref().map(|l| l.pro).unwrap_or(false),
        plan: lic.as_ref().map(|l| l.plan.clone()).unwrap_or_else(|| "free".to_string()),
        max_folders: lic.as_ref().map(|l| l.max_folders).unwrap_or(1),
        has_token: !s.token.is_empty(),
        telegram_linked: s.telegram_linked && !s.token.is_empty(),
        token_tail: s.token.chars().skip(s.token.chars().count().saturating_sub(4)).collect(),
        telemetry_off: s.telemetry_off,
        follow_links: s.follow_links,
        show_founder: show_founder_flag,
        needs_reauth,
        first_full_sync,
        device_id: s.device_id.clone(),
    }
}

// ---------- OAuth (PKCE, без client_secret) ----------

fn b64url(bytes: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

// PKCE-пара: verifier храним у себя, challenge (S256) уходит в authorize.
fn pkce_pair() -> Result<(String, String), String> {
    let mut buf = [0u8; 48];
    getrandom::fill(&mut buf).map_err(|e| format!("RNG: {e}"))?;
    let verifier = b64url(&buf); // 48 байт -> 64 url-safe символа (в диапазоне 43..128)
    let challenge = b64url(&Sha256::digest(verifier.as_bytes()));
    Ok((verifier, challenge))
}

// Значение query-параметра из первой строки HTTP-запроса ("GET /?code=XXX HTTP/1.1").
// Коды Яндекса url-safe, без процент-кодирования.
fn query_param(request_line: &str, key: &str) -> Option<String> {
    let path = request_line.split_whitespace().nth(1)?;
    let query = path.split_once('?').map(|(_, q)| q).unwrap_or("");
    for pair in query.split('&') {
        if let Some((k, v)) = pair.split_once('=') {
            if k == key {
                return Some(v.to_string());
            }
        }
    }
    None
}

// Дождаться редиректа Яндекса с ?code= на loopback. Шум (favicon) пропускаем.
fn wait_for_code(listener: &TcpListener) -> Result<String, String> {
    listener.set_nonblocking(true).map_err(|error| error.to_string())?;
    let deadline = std::time::Instant::now() + Duration::from_secs(180);
    while std::time::Instant::now() < deadline {
        let mut stream = match listener.accept() {
            Ok((stream, _)) => stream,
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(100));
                continue;
            }
            Err(error) => return Err(error.to_string()),
        };
        let _ = stream.set_nonblocking(false);
        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
        let mut buf = [0u8; 4096];
        let n = stream.read(&mut buf).unwrap_or(0);
        let first = String::from_utf8_lossy(&buf[..n]);
        let first_line = first.lines().next().unwrap_or("");
        if let Some(code) = query_param(first_line, "code") {
            let _ = stream.write_all(
                b"HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nConnection: close\r\n\r\n\
                  <!doctype html><meta charset=utf-8><h2>Done. Close the tab and return to Stereo Disk Sync.</h2>",
            );
            return Ok(code);
        }
        let _ = stream.write_all(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n");
    }
    Err("Время ожидания входа истекло. Попробуйте ещё раз.".into())
}

// Записать токен в rclone.conf (формат бэкенда yandex). token_type ПРИНУДИТЕЛЬНО
// "OAuth": Яндекс отдаёт "bearer", но rclone для yandex шлёт "Authorization: OAuth".
fn write_rclone_token(
    app: &AppHandle,
    access: &str,
    refresh: Option<&str>,
    expires_in: i64,
) -> Result<(), String> {
    let expiry = (chrono::Utc::now() + chrono::Duration::seconds(expires_in.max(0)))
        .to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
    let mut token = serde_json::json!({
        "access_token": access,
        "token_type": "OAuth",
        "expiry": expiry,
    });
    if let Some(r) = refresh {
        token["refresh_token"] = serde_json::Value::String(r.to_string());
    }
    let conf = format!(
        "[{REMOTE_NAME}]\ntype = yandex\ntoken = {}\n",
        serde_json::to_string(&token).map_err(|e| e.to_string())?
    );
    let path = rclone_conf(app);
    #[cfg(target_os = "macos")]
    {
        use std::os::unix::fs::OpenOptionsExt;

        let temp = path.with_file_name(format!("rclone.conf.{}.tmp", new_device_id()));
        let mut file = fs::OpenOptions::new().write(true).create_new(true).mode(0o600)
            .open(&temp).map_err(|e| format!("запись rclone.conf: {e}"))?;
        let result = file.write_all(conf.as_bytes())
            .and_then(|_| file.sync_all())
            .and_then(|_| fs::rename(&temp, &path));
        if result.is_err() {
            let _ = fs::remove_file(&temp);
        }
        result.map_err(|e| format!("запись rclone.conf: {e}"))
    }
    #[cfg(not(target_os = "macos"))]
    fs::write(path, conf).map_err(|e| format!("запись rclone.conf: {e}"))
}

// OAuth-вход по PKCE: открываем браузер, ловим code на loopback, меняем на токен
// БЕЗ секрета, пишем токен в rclone.conf (rclone сам OAuth больше не делает).
#[tauri::command]
async fn login(app: AppHandle) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || login_blocking(app))
        .await.map_err(|e| e.to_string())?
}

fn login_blocking(app: AppHandle) -> Result<(), String> {
    let r = login_impl(&app);
    match &r {
        Ok(_) => send_ev(&app, "login_succeeded", serde_json::json!({})),
        Err(e) => send_ev(&app, "login_failed", serde_json::json!({ "reason": e })),
    }
    r
}

fn login_impl(app: &AppHandle) -> Result<(), String> {
    let (verifier, challenge) = pkce_pair()?;
    let redirect = format!("http://127.0.0.1:{REDIRECT_PORT}/");
    let redirect_enc = format!("http%3A%2F%2F127.0.0.1%3A{REDIRECT_PORT}%2F");

    // Слушатель поднимаем ДО открытия браузера, чтобы не потерять быстрый редирект.
    let listener = TcpListener::bind(("127.0.0.1", REDIRECT_PORT))
        .map_err(|e| format!("порт {REDIRECT_PORT} занят: {e}"))?;

    let auth_url = format!(
        "https://oauth.yandex.ru/authorize?response_type=code&client_id={CLIENT_ID}\
         &redirect_uri={redirect_enc}&code_challenge={challenge}&code_challenge_method=S256\
         &scope=cloud_api:disk.read%20cloud_api:disk.write%20cloud_api:disk.info"
    );
    app.opener()
        .open_url(&auth_url, None::<&str>)
        .map_err(|e| format!("не удалось открыть браузер: {e}"))?;

    let code = wait_for_code(&listener)?;

    // Обмен code -> token БЕЗ client_secret (PKCE), через системный curl.
    let body = http_post_form(
        "https://oauth.yandex.ru/token",
        &[
            ("grant_type", "authorization_code"),
            ("code", &code),
            ("code_verifier", &verifier),
            ("client_id", CLIENT_ID),
            ("redirect_uri", &redirect),
        ],
    )?;
    let tok: serde_json::Value = match serde_json::from_str(&body) {
        Ok(v) => v,
        Err(e) => {
            // тело логируем ТОЛЬКО при провале разбора (валидного токена в нём нет)
            append_log(
                app,
                &format!(
                    "token parse FAIL, {} байт, начало: {:?}",
                    body.len(),
                    scrub(&body.chars().take(150).collect::<String>())
                ),
            );
            return Err(format!("разбор токена ({} байт): {e}", body.len()));
        }
    };
    // Яндекс мог вернуть JSON-ошибку (например, истёкший code) — покажем по-человечески.
    if let Some(err) = tok.get("error_description").and_then(|v| v.as_str()) {
        return Err(format!("Яндекс отклонил вход: {err}"));
    }

    let access = tok
        .get("access_token")
        .and_then(|v| v.as_str())
        .ok_or("в ответе нет access_token")?;
    let expires_in = tok.get("expires_in").and_then(|v| v.as_i64()).unwrap_or(0);
    let refresh = tok.get("refresh_token").and_then(|v| v.as_str());

    {
        let state = app.state::<AppState>();
        let mut cached = state.cloud.lock().unwrap_or_else(|e| e.into_inner());
        write_rclone_token(app, access, refresh, expires_in)?;
        *cached = CloudProfile::default();
    }
    if is_authed(app) {
        let app = app.clone();
        std::thread::spawn(move || refresh_cloud(&app));
        Ok(())
    } else {
        Err("токен записан, но конфиг не подтвердился".into())
    }
}

// Раздел облака под локальную папку: StereoDiskSync/<имя папки>.
fn remote_for(path: &str) -> String {
    let base = Path::new(path)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("Sync");
    format!("{REMOTE_NAME}:{REMOTE_SUBDIR}/{base}")
}

// Выбрать/сменить ОСНОВНУЮ папку: заменяет весь список одной парой (режим folder).
#[tauri::command]
fn set_folder(app: AppHandle, path: String) -> Result<(), String> {
    if path.trim().is_empty() {
        return Err("Пустой путь".into());
    }
    if !Path::new(&path).is_dir() {
        return Err("Папка не существует".into());
    }
    let remote = remote_for(&path);
    let state = app.state::<AppState>();
    {
        let mut s = state.settings.lock().unwrap_or_else(|e| e.into_inner());
        s.folders = vec![FolderCfg { local: path, remote, initialized: false, upload_only: false }];
        s.paused = false;
        s.sync_mode = "folder".to_string();
        mirror_primary(&mut s);
        save_settings(&app, &s);
    }
    *state.folder_status.lock().unwrap_or_else(|e| e.into_inner()) = Vec::new();
    scan_links_bg(&app); // предупредить, если в папке ссылки (rclone их пропустит)
    Ok(())
}

// Добавить ЕЩЁ папку в синк (Pro-мультипапки). Дубли по локальному пути игнорируем.
#[tauri::command]
fn add_folder(app: AppHandle, path: String) -> Result<(), String> {
    if path.trim().is_empty() {
        return Err("Пустой путь".into());
    }
    if !Path::new(&path).is_dir() {
        return Err("Папка не существует".into());
    }
    // Лимит папок по тарифу: free=1, channel(подписка)=2, pro=∞.
    let limit = max_folders(&app);
    let count = {
        app.state::<AppState>()
            .settings
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .folders
            .len() as u32
    };
    if count >= limit {
        return Err("FOLDER_LIMIT".into()); // фронт покажет «подписка на канал / Pro»
    }
    let state = app.state::<AppState>();
    {
        let mut s = state.settings.lock().unwrap_or_else(|e| e.into_inner());
        if s.sync_mode == "full_disk" {
            return Err("Сначала выйдите из режима «весь Диск»".into());
        }
        if s.folders.iter().any(|f| f.local == path) {
            return Err("Эта папка уже синхронизируется".into());
        }
        let remote = remote_for(&path);
        s.folders.push(FolderCfg { local: path, remote, initialized: false, upload_only: false });
        mirror_primary(&mut s);
        save_settings(&app, &s);
    }
    send_ev(&app, "folder_added", serde_json::json!({}));
    Ok(())
}

// Сменить путь у папки по индексу (перевыбор). Сбрасывает initialized -> первый --resync.
#[tauri::command]
fn change_folder(app: AppHandle, idx: usize, path: String) -> Result<(), String> {
    if path.trim().is_empty() {
        return Err("Пустой путь".into());
    }
    if !Path::new(&path).is_dir() {
        return Err("Папка не существует".into());
    }
    let state = app.state::<AppState>();
    {
        let mut s = state.settings.lock().unwrap_or_else(|e| e.into_inner());
        if idx >= s.folders.len() {
            return Err("Нет такой папки".into());
        }
        if s.folders.iter().enumerate().any(|(i, f)| i != idx && f.local == path) {
            return Err("Эта папка уже синхронизируется".into());
        }
        let remote = if s.sync_mode == "full_disk" {
            format!("{REMOTE_NAME}:")
        } else {
            remote_for(&path)
        };
        let upload_only = s.folders[idx].upload_only; // режим папки сохраняем при смене пути
        s.folders[idx] = FolderCfg { local: path, remote, initialized: false, upload_only };
        mirror_primary(&mut s);
        save_settings(&app, &s);
    }
    *state.folder_status.lock().unwrap_or_else(|e| e.into_inner()) = Vec::new();
    scan_links_bg(&app);
    Ok(())
}

// Убрать папку из синка по индексу (файлы НЕ трогаем, только перестаём синкать).
#[tauri::command]
fn remove_folder(app: AppHandle, idx: usize) -> Result<(), String> {
    let state = app.state::<AppState>();
    {
        let mut s = state.settings.lock().unwrap_or_else(|e| e.into_inner());
        if idx >= s.folders.len() {
            return Err("Нет такой папки".into());
        }
        s.folders.remove(idx);
        if s.folders.is_empty() {
            s.sync_mode = "folder".to_string();
        }
        mirror_primary(&mut s);
        save_settings(&app, &s);
    }
    *state.folder_status.lock().unwrap_or_else(|e| e.into_inner()) = Vec::new();
    scan_links_bg(&app);
    Ok(())
}

#[tauri::command]
async fn sync_now(app: AppHandle) -> Result<SyncStatus, String> {
    tauri::async_runtime::spawn_blocking(move || do_sync(&app))
        .await.map_err(|e| e.to_string())
}

#[tauri::command]
fn set_paused(app: AppHandle, paused: bool) {
    let state = app.state::<AppState>();
    let mut s = state.settings.lock().unwrap_or_else(|e| e.into_inner());
    s.paused = paused;
    save_settings(&app, &s);
}

#[tauri::command]
fn set_telemetry(app: AppHandle, off: bool) {
    let state = app.state::<AppState>();
    let mut s = state.settings.lock().unwrap_or_else(|e| e.into_inner());
    s.telemetry_off = off;
    save_settings(&app, &s);
}

// Симлинки (--copy-links). Доступно с Подписки и выше (канал даёт max_folders>=2), не только Pro.
#[tauri::command]
fn set_follow_links(app: AppHandle, on: bool) -> Result<(), String> {
    if on && max_folders(&app) < 2 {
        return Err("SUB_REQUIRED".into());
    }
    let state = app.state::<AppState>();
    let mut s = state.settings.lock().unwrap_or_else(|e| e.into_inner());
    s.follow_links = on;
    save_settings(&app, &s);
    Ok(())
}

// Переключить папку в «архив»-режим (upload_only) или обратно в зеркало. Сбрасываем
// initialized: bisync-базис прошлого режима более не годится, следующий прогон переинициализирует.
#[tauri::command]
fn set_upload_only(app: AppHandle, idx: usize, on: bool) -> Result<(), String> {
    let state = app.state::<AppState>();
    {
        let mut s = state.settings.lock().unwrap_or_else(|e| e.into_inner());
        let f = s.folders.get_mut(idx).ok_or("Нет такой папки")?;
        if f.upload_only == on {
            return Ok(());
        }
        f.upload_only = on;
        f.initialized = false;
        mirror_primary(&mut s);
        save_settings(&app, &s);
    }
    *state.folder_status.lock().unwrap_or_else(|e| e.into_inner()) = Vec::new();
    Ok(())
}

// Открыть локальную корзину симлинков в Проводнике (создать, если ещё нет).
#[tauri::command]
fn open_trash(app: AppHandle) -> Result<(), String> {
    let trash = config_dir(&app).join("trash");
    fs::create_dir_all(&trash).map_err(|e| e.to_string())?;
    app.opener()
        .open_path(trash.to_string_lossy().into_owned(), None::<&str>)
        .map_err(|e| e.to_string())
}

// Размер локальной корзины (человекочитаемо) для показа рядом с кнопкой. "" если пусто.
#[tauri::command]
fn trash_size(app: AppHandle) -> String {
    fn dir_size(p: &Path) -> u64 {
        let mut total = 0u64;
        if let Ok(rd) = fs::read_dir(p) {
            for e in rd.flatten() {
                let path = e.path();
                if path.is_dir() {
                    total += dir_size(&path);
                } else if let Ok(m) = e.metadata() {
                    total += m.len();
                }
            }
        }
        total
    }
    let sz = dir_size(&config_dir(&app).join("trash"));
    if sz > 0 { bytes_to_human(sz) } else { String::new() }
}

// Авто-чистка локальной корзины: файлы старше 30 дней удаляем (иначе копится бесконечно).
fn prune_trash(app: &AppHandle) {
    let cutoff = std::time::SystemTime::now() - std::time::Duration::from_secs(30 * 24 * 3600);
    fn walk(dir: &Path, cutoff: std::time::SystemTime) {
        if let Ok(rd) = fs::read_dir(dir) {
            for e in rd.flatten() {
                let p = e.path();
                if p.is_dir() {
                    walk(&p, cutoff);
                } else if let Ok(m) = e.metadata() {
                    if m.modified().map(|mt| mt < cutoff).unwrap_or(false) {
                        let _ = fs::remove_file(&p);
                    }
                }
            }
        }
    }
    walk(&config_dir(app).join("trash"), cutoff);
}

// Принудительно перезапросить лицензию с сервера (после «Забрать Pro» / по фокусу окна),
// чтобы смена тарифа на сервере подхватилась без перезапуска. В фоне — не блокируем UI.
#[tauri::command]
fn refresh_license(app: AppHandle) {
    std::thread::spawn(move || {
        fetch_license(&app);
    });
}

// Закрыть founder-баннер (по кнопке): больше не показывать (persist founder_seen).
#[tauri::command]
fn founder_dismiss(app: AppHandle) {
    let state = app.state::<AppState>();
    *state.show_founder.lock().unwrap_or_else(|e| e.into_inner()) = false;
    let mut s = state.settings.lock().unwrap_or_else(|e| e.into_inner());
    s.founder_seen = true;
    save_settings(&app, &s);
}

// Очистить локальную корзину симлинков целиком (по кнопке, с подтверждением в UI).
#[tauri::command]
fn empty_trash(app: AppHandle) -> Result<(), String> {
    let trash = config_dir(&app).join("trash");
    if trash.exists() {
        for e in fs::read_dir(&trash).map_err(|e| e.to_string())?.flatten() {
            let p = e.path();
            if p.is_dir() {
                let _ = fs::remove_dir_all(&p);
            } else {
                let _ = fs::remove_file(&p);
            }
        }
    }
    Ok(())
}

#[tauri::command]
fn set_autostart(app: AppHandle, enable: bool) -> Result<(), String> {
    let mgr = app.autolaunch();
    if enable {
        mgr.enable().map_err(|e| e.to_string())
    } else {
        mgr.disable().map_err(|e| e.to_string())
    }
}

// Собрать журнал (скраб, без токена) и отправить в поддержку одним кликом:
// POST на /diag -> получить id -> открыть бота ?start=diag_<id> (бот цепляет к тикету).
#[tauri::command]
fn send_diagnostics(app: AppHandle) -> Result<(), String> {
    let log = fs::read_to_string(log_file(&app)).unwrap_or_default();
    let scrubbed = scrub(&log);
    let device = {
        let state = app.state::<AppState>();
        let s = state.settings.lock().unwrap_or_else(|e| e.into_inner());
        s.device_id.clone()
    };
    let body = serde_json::json!({
        "device_id": device,
        "v": env!("CARGO_PKG_VERSION"),
        "os": format!("{} {}", std::env::consts::OS, std::env::consts::ARCH),
        "log": scrubbed,
    })
    .to_string();
    // Тело (с журналом) может быть большим -> НЕ передаём аргументом командной строки
    // (лимит длины команды Windows, error 206), а пишем во временный файл и шлём @file.
    let tmp = logs_dir(&app).join("diag_post.json");
    fs::write(&tmp, &body).map_err(|e| format!("запись журнала: {e}"))?;
    let data_arg = format!("@{}", tmp.display());
    let mut cmd = Command::new(curl_bin());
    cmd.args([
        "-s", "-m", "30", "-X", "POST",
        "-H", "Content-Type: application/json",
        "--data-binary", &data_arg,
        "https://disksync.stereosam.ru/diag",
    ]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let out = cmd.output().map_err(|e| format!("curl: {e}"))?;
    let _ = fs::remove_file(&tmp);
    let resp = String::from_utf8_lossy(&out.stdout);
    let v: serde_json::Value =
        serde_json::from_str(&resp).map_err(|_| "сервер не ответил".to_string())?;
    let id = v.get("id").and_then(|x| x.as_str()).ok_or("нет id в ответе")?;
    app.opener()
        .open_url(format!("https://t.me/stereo_sync_bot?start=diag_{id}"), None::<&str>)
        .map_err(|e| e.to_string())?;
    Ok(())
}

// Открыть Telegram-бот поддержки во внешнем приложении.
#[tauri::command]
fn open_support(app: AppHandle) -> Result<(), String> {
    app.opener()
        .open_url("https://t.me/stereo_sync_bot", None::<&str>)
        .map_err(|e| e.to_string())
}

// Сохранить токен человека и стянуть по нему права с сервера. Возвращает план.
#[tauri::command]
fn set_token(app: AppHandle, token: String) -> Result<String, String> {
    {
        let state = app.state::<AppState>();
        let mut s = state.settings.lock().unwrap_or_else(|e| e.into_inner());
        if s.token != token.trim() {
            s.telegram_linked = false;
        }
        s.token = token.trim().to_string();
        // сбросить кэш — заставить перезабрать права под новый токен
        s.lic_cache.clear();
        s.lic_sig.clear();
        s.lic_at = 0;
        save_settings(&app, &s);
    }
    fetch_license(&app);
    match current_entitlement(&app) {
        Some(e) => {
            send_ev(&app, "token_activated", serde_json::json!({ "plan": e.plan }));
            Ok(e.plan)
        }
        None => Err("Не удалось получить права по токену — проверь токен и сеть".into()),
    }
}

// Отвязать аккаунт: убрать токен и кэш прав -> обратно к free. Для смены аккаунта
// и проверки привязки. Настройки папок и вход в Яндекс НЕ трогаем.
#[tauri::command]
fn clear_token(app: AppHandle) -> Result<(), String> {
    let state = app.state::<AppState>();
    let mut s = state.settings.lock().unwrap_or_else(|e| e.into_inner());
    s.token.clear();
    s.telegram_linked = false;
    s.lic_cache.clear();
    s.lic_sig.clear();
    s.lic_at = 0;
    save_settings(&app, &s);
    Ok(())
}

// Выйти из облака: удаляем rclone.conf (там токен) -> is_authed() = false -> экран входа.
// Настройки (папка/режим) в settings.json НЕ трогаем: повторный вход всё восстановит.
#[tauri::command]
fn logout(app: AppHandle) {
    let _ = fs::remove_file(rclone_conf(&app));
    let state = app.state::<AppState>();
    *state.last.lock().unwrap_or_else(|e| e.into_inner()) = SyncStatus::default();
    *state.cloud.lock().unwrap_or_else(|e| e.into_inner()) = CloudProfile::default();
}

// ---------- проверка обновлений (лёгкая, без авто-установки) ----------

#[derive(Serialize, Default)]
struct UpdateInfo {
    current: String,
    latest: String,
    update_available: bool,
    url: String,
    notes: String,
    error: String, // непусто = проверить не удалось (нет сети/сервер недоступен)
}

// "x.y.z" -> (x, y, z). Нечисловые хвосты/мусор -> 0, чтобы сравнение не падало.
fn parse_ver(v: &str) -> (u32, u32, u32) {
    let mut it = v.trim().trim_start_matches('v').split('.').map(|p| {
        p.chars()
            .take_while(|c| c.is_ascii_digit())
            .collect::<String>()
            .parse::<u32>()
            .unwrap_or(0)
    });
    (
        it.next().unwrap_or(0),
        it.next().unwrap_or(0),
        it.next().unwrap_or(0),
    )
}

// Спросить у нашего сервера последнюю версию и сравнить со своей. Скачивание/
// установку НЕ делаем (нет инфраструктуры подписи апдейтов) — только статус +
// ссылка на установщик. Любой сбой сети возвращаем как .error (не паникуем).
#[tauri::command]
fn check_update() -> UpdateInfo {
    let current = env!("CARGO_PKG_VERSION").to_string();
    let mut info = UpdateInfo {
        current: current.clone(),
        url: "https://disksync.stereosam.ru/".into(),
        ..Default::default()
    };
    let body = match http_get("https://disksync.stereosam.ru/version.json") {
        Ok(b) => b,
        Err(e) => {
            info.error = format!("не удалось проверить ({e})");
            return info;
        }
    };
    let v: serde_json::Value = match serde_json::from_str(&body) {
        Ok(v) => v,
        Err(_) => {
            info.error = "ответ сервера обновлений нечитаем".into();
            return info;
        }
    };
    info.latest = v.get("version").and_then(|x| x.as_str()).unwrap_or("").to_string();
    if let Some(u) = v.get("url").and_then(|x| x.as_str()) {
        info.url = u.to_string();
    }
    info.notes = v.get("notes").and_then(|x| x.as_str()).unwrap_or("").to_string();
    if info.latest.is_empty() {
        info.error = "сервер обновлений не вернул версию".into();
        return info;
    }
    info.update_available = parse_ver(&info.latest) > parse_ver(&current);
    info
}

// Открыть произвольный URL во внешнем браузере (для кнопки «Скачать обновление»).
#[tauri::command]
fn open_download(app: AppHandle, url: String) -> Result<(), String> {
    app.opener()
        .open_url(url, None::<&str>)
        .map_err(|e| e.to_string())
}

// Привязка аккаунта одним кликом (24-78): открыть бота с одноразовым nonce; бот
// создаст/свяжет токен под этим nonce, а приложение заберёт его через /claim —
// без ручной вставки. early=true (founder-путь) -> бот ещё пометит early
// (тогда подписка на канал даёт полный Pro). Токен создаётся на стороне бота.
#[tauri::command]
fn bind_telegram(app: AppHandle, early: bool) -> Result<(), String> {
    let nonce = new_device_id(); // 24 hex, одноразовый
    let prefix = if early { "bindearly_" } else { "bind_" };
    let url = format!("https://t.me/stereo_sync_bot?start={prefix}{nonce}");
    app.opener()
        .open_url(url, None::<&str>)
        .map_err(|e| e.to_string())?;
    // Фоновый опрос /claim до ~2 мин: как только бот привязал -> забрать токен и права.
    let h = app.clone();
    std::thread::spawn(move || {
        for _ in 0..40 {
            std::thread::sleep(Duration::from_secs(3));
            if h.state::<AppState>().shutdown.load(Ordering::SeqCst) {
                return;
            }
            let claim = format!("https://disksync.stereosam.ru/claim?nonce={nonce}");
            let body = match http_get(&claim) {
                Ok(b) => b,
                Err(_) => continue,
            };
            let tok = serde_json::from_str::<serde_json::Value>(&body)
                .ok()
                .and_then(|v| v.get("token").and_then(|x| x.as_str()).map(String::from))
                .unwrap_or_default();
            if !tok.is_empty() {
                {
                    let state = h.state::<AppState>();
                    let mut s = state.settings.lock().unwrap_or_else(|e| e.into_inner());
                    s.token = tok;
                    s.telegram_linked = true;
                    s.lic_cache.clear();
                    s.lic_sig.clear();
                    s.lic_at = 0;
                    save_settings(&h, &s);
                }
                fetch_license(&h);
                send_ev(&h, "token_activated", serde_json::json!({ "via": "bind" }));
                return;
            }
        }
    });
    Ok(())
}

// Собрать ОДИН безопасный файл диагностики для поддержки: версия приложения +
// версия rclone + ОС + пути + весь sync.log (очищенный скруббером). rclone.conf с
// токеном НЕ включается by design — мы его даже не читаем. Файл кладём на рабочий
// стол (или в Загрузки) и открываем папку, чтобы юзер сразу нашёл и прислал.
#[tauri::command]
fn collect_diagnostics(app: AppHandle) -> Result<String, String> {
    let s = {
        app.state::<AppState>()
            .settings
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    };
    let log = fs::read_to_string(log_file(&app)).unwrap_or_else(|_| "(журнал пуст)".into());
    let report = format!(
        "=== Stereo Disk Sync — диагностика для поддержки ===\n\
         Версия приложения: {ver}\n\
         {rclone}\n\
         ОС: {os} {arch}\n\
         Дата: {now}\n\
         Папка (ПК): {local}\n\
         Папка (облако): {remote}\n\
         initialized: {init} | paused: {paused}\n\
         (токен НЕ включён — здесь только журнал)\n\n\
         ===== sync.log =====\n{log}\n",
        ver = env!("CARGO_PKG_VERSION"),
        rclone = rclone_version(&app),
        os = std::env::consts::OS,
        arch = std::env::consts::ARCH,
        now = now_str(),
        local = s.local_path,
        remote = s.remote_path,
        init = s.initialized,
        paused = s.paused,
        log = scrub(&log),
    );
    let dir = app
        .path()
        .desktop_dir()
        .or_else(|_| app.path().download_dir())
        .unwrap_or_else(|_| logs_dir(&app));
    let file = dir.join("StereoSync_диагностика.txt");
    fs::write(&file, report).map_err(|e| format!("запись файла: {e}"))?;
    // Показать папку с файлом в Проводнике.
    let _ = app
        .opener()
        .open_path(dir.to_string_lossy().into_owned(), None::<&str>);
    Ok(file.to_string_lossy().into_owned())
}

// ---------- весь диск ----------

fn bytes_to_human(bytes: u64) -> String {
    if bytes >= 1_073_741_824 {
        format!("{:.1} ГБ", bytes as f64 / 1_073_741_824.0)
    } else if bytes >= 1_048_576 {
        format!("{:.0} МБ", bytes as f64 / 1_048_576.0)
    } else if bytes >= 1024 {
        format!("{} КБ", bytes / 1024)
    } else {
        format!("{bytes} Б")
    }
}

// Подсчитать занятый объём Яндекс.Диска через `rclone about --json`.
// About отдаёт квоту (used/total/free) ОДНИМ запросом к API Яндекса, мгновенно.
// Раньше был `size` — он рекурсивно обходил ВЕСЬ Диск (на большом — минуты, живой
// замер дал 13 мин) и падал с «directory not found» на папках, в имени которых есть
// управляющие символы (напр. TAB) — API/rclone такую папку не листит, и весь
// подсчёт валился. About обходит эти проблемы (не листит дерево). Показываем `used`
// — именно столько скачается в режиме «весь Диск».
#[tauri::command]
fn get_disk_size(app: AppHandle) -> Result<String, String> {
    let out = run_rclone(&app, &[
        "about".to_string(),
        format!("{REMOTE_NAME}:"),
        "--json".to_string(),
    ])?;
    if !out.status.success() {
        let e = String::from_utf8_lossy(&out.stderr);
        return Err(friendly_err(&e));
    }
    let body = String::from_utf8_lossy(&out.stdout);
    let v: serde_json::Value = serde_json::from_str(&body)
        .map_err(|_| "нечитаемый ответ rclone about".to_string())?;
    let used = v.get("used").and_then(|x| x.as_u64()).unwrap_or(0);
    Ok(bytes_to_human(used))
}

// Инфо для диалога «весь Диск»: объём облака + свободное место по дискам ПК с
// пометкой «поместится ли» (free >= used). Чтобы юзер не лазил проверять сам.
#[derive(Serialize)]
struct DriveInfo {
    name: String,
    free: String,
    fits: bool,
}
#[derive(Serialize)]
struct WholeDiskInfo {
    cloud_used: String,
    drives: Vec<DriveInfo>,
}

#[tauri::command]
fn whole_disk_info(app: AppHandle) -> Result<WholeDiskInfo, String> {
    let out = run_rclone(&app, &["about".to_string(), format!("{REMOTE_NAME}:"), "--json".to_string()])?;
    if !out.status.success() {
        return Err(friendly_err(&String::from_utf8_lossy(&out.stderr)));
    }
    let v: serde_json::Value = serde_json::from_str(&String::from_utf8_lossy(&out.stdout))
        .map_err(|_| "нечитаемый ответ rclone about".to_string())?;
    let used = v.get("used").and_then(|x| x.as_u64()).unwrap_or(0);
    let mut drives = Vec::new();
    #[cfg(target_os = "macos")]
    {
        let volumes = fs::read_dir("/Volumes").into_iter().flatten().flatten()
            .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
            .map(|entry| entry.path());
        for path in std::iter::once(PathBuf::from("/")).chain(volumes) {
            if let Ok(free) = fs2::available_space(&path) {
                drives.push(DriveInfo {
                    name: path.file_name().map(|name| name.to_string_lossy().into_owned())
                        .unwrap_or_else(|| "Системный диск".into()),
                    free: bytes_to_human(free),
                    fits: free >= used,
                });
            }
        }
    }
    #[cfg(windows)]
    for c in b'C'..=b'Z' {
        let root = format!("{}:\\", c as char);
        if Path::new(&root).exists() {
            if let Ok(free) = fs2::available_space(&root) {
                drives.push(DriveInfo {
                    name: format!("{}:", c as char),
                    free: bytes_to_human(free),
                    fits: free >= used,
                });
            }
        }
    }
    Ok(WholeDiskInfo { cloud_used: bytes_to_human(used), drives })
}

// Переключить на режим «весь диск»: remote = ydisk: (корень), local = выбранная папка.
#[tauri::command]
fn set_full_disk(app: AppHandle, local_path: String) -> Result<(), String> {
    if local_path.trim().is_empty() {
        return Err("Пустой путь".into());
    }
    if !Path::new(&local_path).is_dir() {
        return Err("Папка не существует".into());
    }
    if !is_pro(&app) {
        return Err("PRO_REQUIRED".into()); // «весь Диск» — Pro
    }
    let remote = format!("{REMOTE_NAME}:");
    let state = app.state::<AppState>();
    {
        let mut s = state.settings.lock().unwrap_or_else(|e| e.into_inner());
        s.folders = vec![FolderCfg { local: local_path, remote, initialized: false, upload_only: false }];
        s.paused = false;
        s.sync_mode = "full_disk".to_string();
        mirror_primary(&mut s);
        save_settings(&app, &s);
    }
    *state.folder_status.lock().unwrap_or_else(|e| e.into_inner()) = Vec::new();
    scan_links_bg(&app); // предупредить, если в папке ссылки (rclone их пропустит)
    Ok(())
}

fn new_device_id() -> String {
    let mut buf = [0u8; 12];
    getrandom::fill(&mut buf).unwrap_or(());
    buf.iter().map(|b| format!("{:02x}", b)).collect()
}

const NULL_DEVICE: &str = if cfg!(windows) { "NUL" } else { "/dev/null" };

fn send_ping(app: &AppHandle) {
    let (mode, id, off) = {
        let s = app.state::<AppState>().settings.lock().unwrap_or_else(|e| e.into_inner()).clone();
        (s.sync_mode.clone(), s.device_id.clone(), s.telemetry_off)
    };
    if off || id.is_empty() { return; }
    let url = format!(
        "https://disksync.stereosam.ru/ping?v={}&mode={}&id={}",
        env!("CARGO_PKG_VERSION"), mode, id
    );
    let mut cmd = Command::new(curl_bin());
    cmd.args(["-s", "-m", "15", "-o", NULL_DEVICE, &url]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let _ = cmd.output();
}

// Событийная телеметрия: POST /ev на VPS (коллектор -> metrics.db). Аноним device_id,
// без путей/имён файлов/токенов — только action + props (счётчики/коды). Уважает opt-out.
// Тихо и в фоне (curl), сбой не влияет на UI.
fn send_ev(app: &AppHandle, action: &str, props: serde_json::Value) {
    let state = app.state::<AppState>();
    let (mode, id, off) = {
        let s = state.settings.lock().unwrap_or_else(|e| e.into_inner());
        (s.sync_mode.clone(), s.device_id.clone(), s.telemetry_off)
    };
    if off || id.is_empty() {
        return;
    }
    let body = serde_json::json!({
        "product": "disksync",
        "action": action,
        "props": props,
        "device_id": id,
        "v": env!("CARGO_PKG_VERSION"),
        "mode": mode,
    })
    .to_string();
    std::thread::spawn(move || {
        let mut cmd = Command::new(curl_bin());
        cmd.args([
            "-s", "-m", "15", "-o", NULL_DEVICE, "-X", "POST",
            "-H", "Content-Type: application/json",
            "--data-binary", &body,
            "https://disksync.stereosam.ru/ev",
        ]);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        let _ = cmd.output();
    });
}

fn show_main(app: &AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.show();
        let _ = w.unminimize();
        let _ = w.set_focus();
    }
}

#[cfg_attr(mobile, tauri::mobile_entry_point)]
mod updater;

pub fn run() {
    tauri::Builder::default()
        // single-instance ДОЛЖЕН быть первым плагином. Второй запуск приложения
        // (автозапуск свёрнутым + ручной клик по ярлыку) больше НЕ поднимает второй
        // фоновый цикл синка — иначе два rclone дрались за один замок bisync (.lck),
        // и «deletefile .lck» падал (из тикета пользователя). Вместо второго экземпляра —
        // показываем уже работающее окно.
        .plugin(tauri_plugin_single_instance::init(|app, _args, _cwd| {
            show_main(app);
        }))
        .plugin(
            tauri_plugin_autostart::Builder::new()
                .args(["--minimized"])
                .build(),
        )
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .manage(AppState::default())
        .manage(updater::UpdaterState::default())
        .setup(|app| {
            let handle = app.handle().clone();
            // Подтянуть сохранённые настройки в состояние.
            {
                let mut loaded = load_settings(&handle);
                if cfg!(target_os = "macos") && !settings_file(&handle).exists() {
                    loaded.telemetry_off = true;
                    loaded.autostart_set = true;
                }
                *handle.state::<AppState>().settings.lock().unwrap_or_else(|e| e.into_inner()) = loaded;
            }
            // Founder-баннер «старичкам»: installed_version пуст (этим билдом ещё не помечались)
            // И юзер уже залогинен = апгрейд с прошлой версии. Разово. Свежая установка (не authed)
            // — не показываем. Затем проставляем текущую версию, чтобы больше не считаться старичком.
            {
                let st = handle.state::<AppState>();
                let (was_old, seen) = {
                    let s = st.settings.lock().unwrap_or_else(|e| e.into_inner());
                    (s.installed_version.is_empty(), s.founder_seen)
                };
                let eligible = was_old && !seen && is_authed(&handle);
                *st.show_founder.lock().unwrap_or_else(|e| e.into_inner()) = eligible;
                let mut s = st.settings.lock().unwrap_or_else(|e| e.into_inner());
                s.installed_version = env!("CARGO_PKG_VERSION").to_string();
                save_settings(&handle, &s);
            }
            // Переезд старого лога: до 0.1.8 sync.log лежал в корне конфига (рядом с
            // rclone.conf), теперь в logs/. Перенесём, чтобы история не потерялась.
            {
                let old = config_dir(&handle).join("sync.log");
                let new = log_file(&handle); // создаёт logs/
                if old.exists() && !new.exists() {
                    let _ = fs::rename(&old, &new);
                }
            }
            // Баннер старта: версия приложения + версия rclone + ОС попадают в лог —
            // без этого по логу юзера нельзя понять, какой у него билд (боль 24-30).
            append_log(
                &handle,
                &format!(
                    "=== STEREO Sync v{} запущен | {} | OS {} {} ===",
                    env!("CARGO_PKG_VERSION"),
                    rclone_version(&handle),
                    std::env::consts::OS,
                    std::env::consts::ARCH
                ),
            );
            // Снять протухший замок bisync от прерванного прошлого запуска, чтобы
            // первый же синк не упёрся в LOCK. single-instance гарантирует, что мы
            // единственный экземпляр; живой осиротевший rclone (если есть) файл
            // удалить не даст — это безопасно, разрулит LOCK-ветка do_sync при синке.
            #[cfg(windows)]
            clear_stale_locks(&handle);
            // Скан выбранной папки на ссылки при старте — чтобы предупреждение
            // увидели и те, кто выбрал папку ДО появления этой проверки.
            scan_links_bg(&handle);
            // Автозапуск включён по умолчанию (один раз при первом старте): иначе юзер
            // закроет окно, ребутнётся — синк не поднимется. Ручное выключение уважается.
            {
                let st = handle.state::<AppState>();
                let need = !st.settings.lock().unwrap_or_else(|e| e.into_inner()).autostart_set;
                if need {
                    let _ = handle.autolaunch().enable();
                    let mut s = st.settings.lock().unwrap_or_else(|e| e.into_inner());
                    s.autostart_set = true;
                    save_settings(&handle, &s);
                }
            }
            // ── Системный трей: крестик прячет в трей, синк продолжает идти. ──
            let open_i = MenuItem::with_id(app, "open", "Открыть", true, None::<&str>)?;
            let sync_i =
                MenuItem::with_id(app, "sync", "Синхронизировать сейчас", true, None::<&str>)?;
            let pause_i =
                MenuItem::with_id(app, "pause", "Пауза / возобновить автосинк", true, None::<&str>)?;
            let quit_i = MenuItem::with_id(app, "quit", "Выход", true, None::<&str>)?;
            // Пункт «Обновить» — неактивен, пока апдейт не скачан; подсветится из updater.
            let update_i =
                MenuItem::with_id(app, "update", "Обновлений нет", false, None::<&str>)?;
            let separator = PredefinedMenuItem::separator(app)?;
            let menu = Menu::with_items(app, &[&open_i, &sync_i, &pause_i, &separator])?;
            if !cfg!(target_os = "macos") {
                menu.append(&update_i)?;
            }
            menu.append(&quit_i)?;
            *app.state::<updater::UpdaterState>()
                .menu_item
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = Some(update_i.clone());
            let mut tray = TrayIconBuilder::with_id("main-tray")
                .tooltip("Stereo Disk Sync")
                .menu(&menu)
                .show_menu_on_left_click(cfg!(target_os = "macos"));
            // Иконка трея опциональна: не паниковать, если в сборке её нет.
            if let Some(icon) = app.default_window_icon() {
                tray = tray.icon(icon.clone());
            }
            tray.on_menu_event(|app, event| match event.id.as_ref() {
                    "open" => show_main(app),
                    "sync" => {
                        let h = app.clone();
                        std::thread::spawn(move || {
                            do_sync(&h);
                        });
                    }
                    "pause" => {
                        let st = app.state::<AppState>();
                        let mut s = st.settings.lock().unwrap_or_else(|e| e.into_inner());
                        s.paused = !s.paused;
                        save_settings(app, &s);
                    }
                    "update" => {
                        let h = app.clone();
                        tauri::async_runtime::spawn(async move {
                            let _ = updater::do_apply(h).await;
                        });
                    }
                    "quit" => {
                        let st = app.state::<AppState>();
                        st.shutdown.store(true, Ordering::SeqCst);
                        // Дать текущему bisync дойти до конца (до ~5с), чтобы не
                        // оборвать запись на полуслове и не побить базис bisync.
                        for _ in 0..50 {
                            if !*st.syncing.lock().unwrap_or_else(|e| e.into_inner()) {
                                break;
                            }
                            std::thread::sleep(Duration::from_millis(100));
                        }
                        app.exit(0);
                    }
                    _ => {}
                })
                .on_tray_icon_event(|tray, event| {
                    if let TrayIconEvent::Click {
                        button: MouseButton::Left,
                        button_state: MouseButtonState::Up,
                        ..
                    } = event
                    {
                        show_main(tray.app_handle());
                    }
                })
                .build(app)?;

            // Крестик окна → прячем в трей (не выходим). Выход — только из меню трея.
            if let Some(win) = app.get_webview_window("main") {
                let w = win.clone();
                win.on_window_event(move |e| {
                    if let WindowEvent::CloseRequested { api, .. } = e {
                        api.prevent_close();
                        let _ = w.hide();
                    }
                });
                // Старт по автозапуску Windows → свёрнуты в трей, без всплытия окна.
                if std::env::args().any(|a| a == "--minimized") {
                    let _ = win.hide();
                }
            }

            // Обеспечить уникальный device_id при первом запуске.
            {
                let st = handle.state::<AppState>();
                let need_id = st.settings.lock().unwrap_or_else(|e| e.into_inner()).device_id.is_empty();
                if need_id {
                    let mut s = st.settings.lock().unwrap_or_else(|e| e.into_inner());
                    s.device_id = new_device_id();
                    save_settings(&handle, &s);
                }
            }
            // Анонимный пинг аналитики (тихий, не влияет на UI).
            {
                let h = handle.clone();
                std::thread::spawn(move || {
                    send_ping(&h);
                });
            }
            // Подтянуть объём облака в кэш при старте (в фоне, ~2с, не блокирует окно).
            {
                let h = handle.clone();
                std::thread::spawn(move || {
                    refresh_cloud(&h);
                });
            }
            // Событие запуска сессии (для DAU/retention).
            send_ev(&handle, "app_session", serde_json::json!({}));
            // Рефреш прав с сервера: при старте + каждые 6ч (офлайн-грейс держит 7 дней).
            {
                let h = handle.clone();
                std::thread::spawn(move || loop {
                    fetch_license(&h);
                    for _ in 0..360 {
                        if h.state::<AppState>().shutdown.load(Ordering::SeqCst) {
                            return;
                        }
                        std::thread::sleep(Duration::from_secs(60));
                    }
                });
            }
            // Авто-обновление: при старте — тихо поставить и перезапуститься (в простое
            // синка); во время работы — раз в 30 мин фоново скачать и подсветить трей.
            if !cfg!(target_os = "macos") {
                updater::spawn_periodic(handle.clone());
                tauri::async_runtime::spawn(updater::apply_on_start(handle.clone()));
            }
            // Фоновый цикл синка — тихо, в отдельном потоке. Синкаем сразу при старте
            // (не ждём минуту), затем раз в интервал. Спим короткими шагами, чтобы
            // быстро реагировать на выход (shutdown-флаг) и не оборвать синк.
            std::thread::spawn(move || loop {
                let state = handle.state::<AppState>();
                if state.shutdown.load(Ordering::SeqCst) {
                    return;
                }
                // Суточный heartbeat: раз в календарный день шлём событие независимо от синка/входа,
                // иначе долго висящее приложение со стабильным синком не попадёт в DAU (sync_ok дедуп).
                {
                    let today = chrono::Local::now().format("%Y-%m-%d").to_string();
                    let fire = {
                        let mut hb = state.last_heartbeat.lock().unwrap_or_else(|e| e.into_inner());
                        if *hb != today {
                            *hb = today;
                            true
                        } else {
                            false
                        }
                    };
                    if fire {
                        send_ev(&handle, "heartbeat", serde_json::json!({}));
                    }
                }
                let active = {
                    let s = state.settings.lock().unwrap_or_else(|e| e.into_inner());
                    !s.local_path.is_empty() && !s.paused
                };
                if active && is_authed(&handle) {
                    do_sync(&handle);
                }
                // Интервал по тарифу: Free — 5 мин, Подписка — 3 мин, Pro — 5 сек (почти мгновенно).
                let mut interval = if is_pro(&handle) {
                    PRO_INTERVAL_SECS
                } else if max_folders(&handle) >= 2 {
                    SUB_INTERVAL_SECS
                } else {
                    FREE_INTERVAL_SECS
                };
                // Backoff при застревании (24-74): 3+ подряд падений -> растянуть интервал
                // (×2 за каждое сверх, до 1 часа), чтобы не долбить мёртвый токен / сломанный
                // синк каждые 5 мин у 2-3 «мёртвых» установок. Сбрасывается первым успехом.
                {
                    let cf = *state.consec_fail.lock().unwrap_or_else(|e| e.into_inner());
                    if cf >= 3 {
                        let mult = 1u64 << (cf - 2).min(6); // 2,4,8,...,64
                        interval = interval.saturating_mul(mult).min(3600);
                    }
                }
                for _ in 0..interval {
                    if state.shutdown.load(Ordering::SeqCst) {
                        return;
                    }
                    std::thread::sleep(Duration::from_secs(1));
                }
            });
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            app_view,
            login,
            set_folder,
            add_folder,
            change_folder,
            remove_folder,
            sync_now,
            set_paused,
            set_autostart,
            set_telemetry,
            set_follow_links,
            set_upload_only,
            open_trash,
            trash_size,
            empty_trash,
            founder_dismiss,
            refresh_license,
            open_support,
            logout,
            set_token,
            bind_telegram,
            clear_token,
            send_diagnostics,
            collect_diagnostics,
            check_update,
            open_download,
            get_disk_size,
            whole_disk_info,
            set_full_disk,
            updater::check_now,
            updater::apply_update
        ])
        .build(tauri::generate_context!())
        .expect("error while building Tauri application")
        .run(|_app, _event| {
            #[cfg(target_os = "macos")]
            if let tauri::RunEvent::Reopen { .. } = _event {
                show_main(_app);
            }
        });
}
