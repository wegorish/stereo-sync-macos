// Фоновое авто-обновление через tauri-plugin-updater (подписанные апдейты).
// Механика (как у диктатора — оба живут в трее):
//   • при СТАРТЕ — если есть апдейт, тихо ставим и перезапускаемся (apply_on_start);
//   • во время работы раз в 30 мин — тихо качаем в фон, кладём в PendingUpdate,
//     подсвечиваем трей (tooltip + пункт меню) и шлём событие фронту;
//   • юзер применяет по кнопке/пункту меню (apply_update) — install + restart.
// ВАЖНО (специфика синка): установку НИКОГДА не делаем во время активного bisync —
// иначе оборвём синк на полуслове (побьём базис / оставим .lck). wait_idle() ждёт,
// пока текущий синк закончится.
use std::sync::Mutex;
use std::time::Duration;

use tauri::menu::MenuItem;
use tauri::{AppHandle, Emitter, Manager, Wry};
use tauri_plugin_updater::{Update, UpdaterExt};

use crate::AppState;

const CHECK_EVERY_SECS: u64 = 1800; // 30 минут
const TRAY_ID: &str = "main-tray";

/// Состояние апдейтера: загруженное-но-не-применённое обновление + ручка пункта
/// трея «Обновить», чтобы подсветить его, когда апдейт готов.
pub struct UpdaterState {
    pub pending: Mutex<Option<(Update, Vec<u8>)>>,
    pub menu_item: Mutex<Option<MenuItem<Wry>>>,
}
impl Default for UpdaterState {
    fn default() -> Self {
        Self {
            pending: Mutex::new(None),
            menu_item: Mutex::new(None),
        }
    }
}

/// Дождаться, пока текущий bisync закончится (до ~20с), чтобы install/restart не
/// оборвал синк. Возвращает true, если синк не идёт (можно ставить).
async fn wait_idle(app: &AppHandle) -> bool {
    let Some(st) = app.try_state::<AppState>() else {
        return true;
    };
    for _ in 0..200 {
        if !*st.syncing.lock().unwrap_or_else(|e| e.into_inner()) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let idle = !*st.syncing.lock().unwrap_or_else(|e| e.into_inner());
    idle
}

/// Подсветить готовность апдейта в трее (tooltip + активный пункт меню) и уведомить фронт.
fn mark_ready(app: &AppHandle, version: &str) {
    if let Some(tray) = app.tray_by_id(TRAY_ID) {
        let _ = tray.set_tooltip(Some(format!(
            "Stereo Disk Sync — доступно обновление {version}"
        )));
    }
    if let Some(state) = app.try_state::<UpdaterState>() {
        if let Some(item) = state.menu_item.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
            let _ = item.set_text(format!("⬆ Обновить и перезапустить (готово {version})"));
            let _ = item.set_enabled(true);
        }
    }
    let _ = app.emit("update_ready", version.to_string());
}

/// Скачать апдейт в фон, сохранить в PendingUpdate, подсветить трей/фронт.
async fn stash_and_notify(app: AppHandle, update: Update) {
    let version = update.version.clone();
    let bytes = match update.download(|_, _| {}, || {}).await {
        Ok(b) => b,
        Err(_) => return,
    };
    if let Some(state) = app.try_state::<UpdaterState>() {
        *state.pending.lock().unwrap_or_else(|e| e.into_inner()) = Some((update, bytes));
    }
    mark_ready(&app, &version);
}

/// СТАРТ: есть апдейт → тихо скачать, дождаться простоя синка, поставить, перезапустить.
pub async fn apply_on_start(app: AppHandle) {
    let Ok(updater) = app.updater() else {
        return;
    };
    if let Ok(Some(update)) = updater.check().await {
        if let Ok(bytes) = update.download(|_, _| {}, || {}).await {
            wait_idle(&app).await;
            if update.install(bytes).is_ok() {
                app.restart();
            }
        }
    }
}

/// ПЕРИОДИЧЕСКИ во время работы: тихо скачать в фон и подсветить трей (без рестарта).
async fn check_and_download(app: AppHandle) {
    if let Some(state) = app.try_state::<UpdaterState>() {
        if state.pending.lock().unwrap_or_else(|e| e.into_inner()).is_some() {
            return; // уже скачано — ждём разрешения юзера
        }
    }
    let Ok(updater) = app.updater() else {
        return;
    };
    if let Ok(Some(update)) = updater.check().await {
        stash_and_notify(app, update).await;
    }
}

/// Фоновый цикл периодической проверки (раз в 30 мин).
pub fn spawn_periodic(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(CHECK_EVERY_SECS)).await;
            check_and_download(app.clone()).await;
        }
    });
}

/// Ручная проверка (кнопка «Проверить обновления»). Быстрый ответ found/last/ошибка;
/// саму загрузку запускаем в фон — готовность придёт событием update_ready.
#[tauri::command]
pub async fn check_now(app: AppHandle) -> Result<String, String> {
    // Уже скачано и ждёт применения.
    if let Some(state) = app.try_state::<UpdaterState>() {
        if state.pending.lock().unwrap_or_else(|e| e.into_inner()).is_some() {
            return Ok("ready".into());
        }
    }
    let updater = app.updater().map_err(|e| e.to_string())?;
    match updater.check().await {
        Ok(Some(update)) => {
            let v = update.version.clone();
            tauri::async_runtime::spawn(stash_and_notify(app.clone(), update));
            Ok(format!("downloading:{v}"))
        }
        Ok(None) => Ok("last".into()),
        Err(e) => Err(e.to_string()),
    }
}

/// Применить скачанное обновление (кнопка/пункт трея): дождаться простоя синка,
/// поставить, перезапустить.
pub async fn do_apply(app: AppHandle) -> Result<(), String> {
    let pending = {
        let state = app.state::<UpdaterState>();
        let mut g = state.pending.lock().unwrap_or_else(|e| e.into_inner());
        g.take()
    };
    let (update, bytes) = pending.ok_or_else(|| "нет загруженного обновления".to_string())?;
    wait_idle(&app).await;
    update.install(bytes).map_err(|e| e.to_string())?;
    app.restart();
}

#[tauri::command]
pub async fn apply_update(app: AppHandle) -> Result<(), String> {
    do_apply(app).await
}
