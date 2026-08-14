const { invoke } = window.__TAURI__.core;
const dialog = window.__TAURI__.dialog;
const { listen } = window.__TAURI__.event;

const $ = (id) => document.getElementById(id);
let pollTimer = null;
let cur = {}; // последний AppView (для проверки тарифа в обработчиках кликов)

function openTariff() {
  $("tariff-overlay").classList.remove("hidden");
}

// Отдельное окно ввода токена (минимум: поле + Применить + Получить ключ).
function openKey() {
  $("kd-err").classList.add("hidden");
  $("kd-manual").classList.add("hidden"); // ручной ввод свёрнут по умолчанию
  $("kd-wait").classList.add("hidden");
  const hasTok = !!(cur && cur.has_token);
  if (hasTok) {
    $("kd-cur-val").textContent = "●●●" + (cur.token_tail || "");
    $("kd-current").classList.remove("hidden");
    $("btn-kd-bind").textContent = "✓ Telegram привязан";
    $("kd-input").placeholder = "вставь новый токен…";
  } else {
    $("kd-current").classList.add("hidden");
    $("btn-kd-bind").textContent = "🔗 Связать с Telegram";
    $("kd-input").placeholder = "вставь токен…";
  }
  $("btn-kd-reset").classList.toggle("hidden", !hasTok);
  $("key-overlay").classList.remove("hidden");
}

// Опрос состояния после «Связать с Telegram» (24-78): rust-поток забирает токен через
// /claim, а мы обновляем UI, как только has_token появился. ~2 мин, шаг 3с.
async function bindPoll() {
  for (let i = 0; i < 40; i++) {
    await new Promise((r) => setTimeout(r, 3000));
    await refresh();
    if (cur && cur.has_token) {
      $("key-overlay").classList.add("hidden");
      $("kd-wait").classList.add("hidden");
      return;
    }
  }
  $("kd-wait").classList.add("hidden");
}

function showView(name) {
  for (const v of ["loading", "login", "folder", "main"]) {
    $(`view-${v}`).classList.toggle("hidden", v !== name);
  }
}

function render(view) {
  cur = view;
  // Founder-баннер ранним (показывается один раз при апгрейде; скрыт, пока сервер/сетап не решил).
  $("founder-overlay").classList.toggle("hidden", !view.show_founder);
  // Версия в футере + строка аккаунта облака (видна только после входа).
  if (view.version) $("app-version").textContent = "v" + view.version;
  // Тариф-чип в футере рядом со «STEREO AI» (Free / Pro / Ultimate).
  const chip = $("tier-chip");
  if (!view.authed) {
    chip.style.display = "none";
  } else {
    chip.style.display = "";
    if (view.plan === "ultimate") {
      chip.textContent = "Ultimate";
      chip.className = "tier-chip ultimate";
    } else if (view.pro) {
      chip.textContent = "Pro";
      chip.className = "tier-chip pro";
    } else if (view.plan === "channel" || (view.max_folders || 1) >= 2) {
      chip.textContent = "Подписка";
      chip.className = "tier-chip channel";
    } else {
      chip.textContent = "Free";
      chip.className = "tier-chip free";
    }
  }
  // Строка-токен в шапке: «🔑 токен ●●●2457  сменить» / «🔑 ключ  ввести» (стиль Диктатора).
  $("hdr-key").style.display = view.authed ? "flex" : "none";
  if (view.authed) {
    if (view.has_token) {
      $("kr-text").textContent = "токен ●●●" + (view.token_tail || "");
      $("btn-key").textContent = "сменить";
    } else {
      $("kr-text").textContent = "ключ";
      $("btn-key").textContent = "ввести";
    }
  }
  $("hdr-acct").style.display = view.authed ? "flex" : "none";
  if (view.authed) {
    $("acct-name").textContent = view.cloud_name || "Облако";
    if (view.cloud_used && view.cloud_total) {
      $("acct-quota").textContent = `занято ${view.cloud_used} из ${view.cloud_total}`;
      $("acct-bar").style.width = (view.cloud_pct || 0) + "%";
      $("acct-bar").parentElement.style.display = "";
    } else {
      $("acct-quota").textContent = "подключён";
      $("acct-bar").parentElement.style.display = "none";
    }
  }

  if (!view.authed) {
    showView("login");
    $("hdr-badge").style.display = "none";
  } else if (!view.configured) {
    showView("folder");
    $("hdr-badge").style.display = "none";
  } else {
    showView("main");
    const isFullDisk = view.sync_mode === "full_disk";

    // Верхний бейдж не нужен (тариф — внизу у STEREO AI, статус — у каждой папки).
    $("hdr-badge").style.display = "none";

    renderFolders(view, isFullDisk);

    // Баннеры состояния: протух токен Яндекса (Fix B) / идёт первая полная синхронизация (Fix C).
    $("reauth-banner").classList.toggle("hidden", !view.needs_reauth);
    $("fullsync-banner").classList.toggle("hidden", !view.first_full_sync);

    // Предупреждение о ссылках в папке (rclone их пропускает — файлы за ними не синкаются)
    const lw = view.links_warn || "";
    $("m-links").textContent = lw;
    $("m-links").classList.toggle("hidden", !lw);

    $("t-pause").checked = view.paused;
    $("t-autostart").checked = view.autostart;
    $("t-follow-links").checked = view.follow_links;
    // Корзина симлинков видна только когда следование по ссылкам включено.
    const tr = $("trash-row");
    if (view.follow_links) {
      tr.classList.remove("hidden");
      invoke("trash_size")
        .then((sz) => { $("trash-size").textContent = sz ? " · " + sz : " · пусто"; })
        .catch(() => {});
    } else {
      tr.classList.add("hidden");
    }

    $("card-label-folder").textContent = isFullDisk ? "Весь Яндекс.Диск" : "Папки синхронизации";
    // «Весь Диск» и «добавить папку» прячем в режиме full_disk.
    $("wd-section").classList.toggle("hidden", isFullDisk);
    $("btn-add-folder").style.display = isFullDisk ? "none" : "";

    // Кнопка всегда «Добавить папку»; гейт по лимиту (1 free / 2 подписка / ∞ Pro) — по клику.
    const count = (view.folders || []).length;
    const atLimit = count >= view.max_folders;
    const addBtn = $("btn-add-folder");
    // На лимите подписки (2 папки) следующая — за Pro: вешаем замок. На free-лимите (1) 2-я идёт
    // за подписку (бесплатно) — замок Pro не вешаем.
    const needPro = atLimit && !view.pro && (view.max_folders || 1) >= 2;
    addBtn.innerHTML = needPro
      ? '➕ Добавить папку <span class="pro-tag">🔒 Pro</span>'
      : "➕ Добавить папку";
    addBtn.classList.toggle("locked", atLimit);
    // «Весь Диск» = Pro.
    const wdTag = view.pro ? "" : ' <span class="pro-tag">🔒 Pro</span>';
    const wdTitle = document.querySelector("#btn-whole-disk .btn-dashed-title");
    if (wdTitle) wdTitle.innerHTML = "Синхронизировать весь Яндекс.Диск" + wdTag;
    $("btn-whole-disk").classList.toggle("locked", !view.pro);
  }
}

// "2026-08-03 01:34:48" -> "01:34" (в узкой строке статуса дата не нужна).
function shortTime(t) {
  const p = (t || "").split(" ");
  return p.length > 1 ? p[1].slice(0, 5) : t;
}

// Длинный путь -> крошки «…\родитель\папка» (полный — в тултипе). Короткий (<=2 сегмента) — как есть.
function shortPath(p) {
  const parts = (p || "").split(/[\\/]/).filter(Boolean);
  if (parts.length <= 2) return p;
  return "…\\" + parts.slice(-2).join("\\");
}

// Отрисовать компактную карточку на каждую папку: крошки пути + действия + мелкий статус.
function renderFolders(view, isFullDisk) {
  const list = $("folders-list");
  list.innerHTML = "";
  (view.folders || []).forEach((f, i) => {
    let dotCls = "dot", stTxt, stTime = "";
    if (view.syncing) {
      dotCls += " busy";
      stTxt = isFullDisk
        ? "Синхронизация всего Диска — первый раз долго, не закрывайте"
        : "Синхронизация…";
    } else if (f.time) {
      dotCls += f.ok ? " ok" : " err";
      stTxt = f.message;
      stTime = " · " + shortTime(f.time);
    } else {
      stTxt = f.message || "Ожидание";
    }
    const isErr = !view.syncing && f.time && !f.ok;
    const full = isFullDisk ? "Весь Диск → " + f.local : f.local;
    const disp = isFullDisk ? full : shortPath(f.local);
    const card = document.createElement("div");
    card.className = "fc";
    card.innerHTML =
      '<div class="r1"><span class="' + dotCls + '"></span>' +
      '<span class="p"></span>' +
      '<span class="act"><button class="link ch" data-idx="' + i + '">сменить</button>' +
      '<button class="xrm" data-idx="' + i + '" title="Удалить папку из синка">✕</button></span></div>' +
      '<div class="st' + (isErr ? " err" : "") + '"></div>';
    // Строка режима папки (не показываем для «весь Диск» — там всегда зеркало).
    let modeRow = "";
    if (!isFullDisk) {
      const mtxt = f.upload_only ? "⬆️ Только выгрузка" : "🔁 Зеркало";
      modeRow =
        '<div class="mode"><span class="mtxt">Режим: ' + mtxt + "</span>" +
        '<button class="link mo" data-idx="' + i + '" data-on="' +
        (f.upload_only ? "1" : "0") + '">изменить</button></div>';
    }
    card.innerHTML += modeRow;
    const p = card.querySelector(".p");
    p.textContent = disp;
    p.title = full;
    card.querySelector(".st").textContent = stTxt + stTime;
    list.appendChild(card);
  });
  // Переключение режима папки: зеркало ⇄ только выгрузка (архив)
  list.querySelectorAll(".mo").forEach((b) =>
    b.addEventListener("click", async () => {
      const turnOn = b.dataset.on !== "1"; // сейчас выключен → включаем архив
      const msg = turnOn
        ? "Включить режим «Только выгрузка» (архив)?\n\nФайлы из этой папки уезжают в облако, но если вы удалите или перенесёте их на компьютере — в облаке они ОСТАНУТСЯ. Удобно, чтобы освобождать место на диске.\n\nОбратно из облака на компьютер файлы при этом НЕ скачиваются."
        : "Вернуть режим «Зеркало» (двусторонний)?\n\nПапка на компьютере и в облаке снова будут одинаковыми: удаление файла на ПК удалит его и в облаке.";
      const ok = await dialog.ask(msg, {
        title: "STEREO Sync",
        kind: "warning",
        okLabel: turnOn ? "Включить архив" : "Вернуть зеркало",
        cancelLabel: "Отмена",
      });
      if (!ok) return;
      try {
        await invoke("set_upload_only", { idx: Number(b.dataset.idx), on: turnOn });
        await refresh();
        invoke("sync_now").then(refresh);
      } catch (e) {
        console.error("set_upload_only failed", e);
      }
    })
  );
  // «сменить» — перевыбрать путь этой папки
  list.querySelectorAll(".ch").forEach((b) =>
    b.addEventListener("click", async () => {
      try {
        const sel = await dialog.open({ directory: true, multiple: false });
        if (!sel) return;
        await invoke("change_folder", { idx: Number(b.dataset.idx), path: sel });
        await refresh();
        invoke("sync_now").then(refresh);
      } catch (e) {
        console.error("change_folder failed", e);
      }
    })
  );
  // «✕» — удалить папку из синка, с подтверждением
  list.querySelectorAll(".xrm").forEach((b) =>
    b.addEventListener("click", async () => {
      const ok = await dialog.ask(
        "Удалить эту папку из синхронизации?\nФайлы на компьютере и в облаке останутся — просто перестанем их синхронизировать.",
        { title: "STEREO Sync", kind: "warning", okLabel: "Удалить", cancelLabel: "Отмена" }
      );
      if (!ok) return;
      try {
        await invoke("remove_folder", { idx: Number(b.dataset.idx) });
      } catch (e) {
        console.error("remove_folder failed", e);
      }
      await refresh();
    })
  );
}

async function refresh() {
  try {
    const view = await invoke("app_view");
    render(view);
  } catch (e) {
    console.error("app_view failed", e);
  }
}

async function onLogin() {
  $("login-err").classList.add("hidden");
  $("login-hint").classList.remove("hidden");
  $("btn-login").disabled = true;
  try {
    await invoke("login");
    await refresh();
  } catch (e) {
    $("login-err").textContent = String(e);
    $("login-err").classList.remove("hidden");
  } finally {
    $("btn-login").disabled = false;
    $("login-hint").classList.add("hidden");
  }
}

async function onPickFolder(errId) {
  try {
    const selected = await dialog.open({ directory: true, multiple: false });
    if (!selected) return;
    await invoke("set_folder", { path: selected });
    await refresh();
    // первый синк сразу
    invoke("sync_now").then(refresh);
  } catch (e) {
    if (errId) {
      $(errId).textContent = String(e);
      $(errId).classList.remove("hidden");
    }
  }
}

async function onSyncNow() {
  $("btn-sync").disabled = true;
  try {
    await invoke("sync_now");
  } catch (e) {
    console.error(e);
  } finally {
    $("btn-sync").disabled = false;
    await refresh();
  }
}

// Лёгкая проверка обновлений: спрашиваем сервер, показываем статус/кнопку.
// manual=true — пользователь нажал кнопку (показываем «Проверка…» и ошибки);
// автозапуск (manual=false) молчит при сбое сети, чтобы не мозолить глаза.
async function checkUpdate(manual) {
  const txt = $("upd-text");
  if (manual) txt.textContent = "Проверка обновлений…";
  try {
    const r = await invoke("check_now");
    if (r === "ready") {
      showUpdateReady(currentReadyVersion);
    } else if (typeof r === "string" && r.startsWith("downloading:")) {
      txt.textContent = `Найдено обновление ${r.slice(12)} — скачиваю…`;
    } else if (manual) {
      // r === "last"
      txt.textContent = "У вас последняя версия";
    }
  } catch (e) {
    console.error("check_now failed", e);
    if (manual) txt.textContent = "Не удалось проверить обновления";
  }
}

// Обновление скачано в фон и готово к установке: показываем кнопку → apply_update
// (тихая установка + перезапуск). То же событие подсвечивает пункт в трее.
let currentReadyVersion = "";
function showUpdateReady(version) {
  currentReadyVersion = version || currentReadyVersion;
  const txt = $("upd-text");
  const btn = $("btn-update");
  const recheck = $("btn-checkupd");
  txt.textContent = `Скачано обновление ${currentReadyVersion} — готово к установке`;
  recheck.classList.add("hidden");
  btn.textContent = "⬆ Обновить и перезапустить";
  btn.classList.remove("hidden");
  btn.onclick = () =>
    invoke("apply_update").catch((e) => console.error("apply_update failed", e));
}

// ---------- весь диск ----------

async function onWholeDiskOpen() {
  if (!cur.pro) { openTariff(); return; } // «весь Диск» — Pro
  $("wd-overlay").classList.remove("hidden");
  $("wd-size-val").textContent = "Подсчёт…";
  $("wd-drives").innerHTML = "";
  try {
    const info = await invoke("whole_disk_info");
    $("wd-size-val").textContent = info.cloud_used;
    const list = $("wd-drives");
    list.innerHTML = "";
    (info.drives || []).forEach((d) => {
      const div = document.createElement("div");
      div.className = "wd-drive " + (d.fits ? "ok" : "no");
      div.innerHTML =
        '<span class="wd-dl"></span><span class="wd-df"></span><span class="wd-dr"></span>';
      div.querySelector(".wd-dl").textContent = d.name;
      div.querySelector(".wd-df").textContent = "свободно " + d.free;
      div.querySelector(".wd-dr").textContent = d.fits ? "✓ поместится" : "⚠ не хватит";
      list.appendChild(div);
    });
  } catch (e) {
    $("wd-size-val").textContent = "Не удалось получить (" + String(e) + ")";
  }
}

async function onWholeDiskConfirm() {
  const btn = $("btn-wd-confirm");
  const err = $("wd-err");
  err.classList.add("hidden");
  try {
    const selected = await dialog.open({ directory: true, multiple: false });
    if (!selected) return;
    btn.disabled = true;
    err.textContent = "Запускаю синхронизацию…";
    err.classList.remove("hidden");
    await invoke("set_full_disk", { localPath: selected });
    $("wd-overlay").classList.add("hidden");
    await refresh();
    // Первый синк всего Диска идёт долго и молча внутри rclone — статус покажет опрос.
    invoke("sync_now").then(refresh).catch((e) => console.error("sync_now failed", e));
  } catch (e) {
    // РАНЬШЕ ошибка молча уходила только в console → окно «зависало» без причины.
    err.textContent = "Не удалось запустить: " + String(e);
    err.classList.remove("hidden");
  } finally {
    btn.disabled = false;
  }
}

window.addEventListener("DOMContentLoaded", () => {
  $("btn-login").addEventListener("click", onLogin);
  // Баннер «войти заново» при протухшем токене (Fix B) — переиспользуем OAuth-флоу login.
  $("btn-reauth").addEventListener("click", async () => {
    const b = $("btn-reauth");
    b.disabled = true;
    try { await invoke("login"); } catch (e) { console.error("reauth login failed", e); }
    b.disabled = false;
    refresh();
  });
  $("btn-folder").addEventListener("click", () => onPickFolder("folder-err"));
  $("btn-add-folder").addEventListener("click", async () => {
    const count = (cur.folders || []).length;
    if (count >= (cur.max_folders || 1)) {
      // лимит: 2-я папка (free) -> канал; дальше -> Pro
      if ((cur.max_folders || 1) <= 1) $("channel-overlay").classList.remove("hidden");
      else openTariff();
      return;
    }
    try {
      const sel = await dialog.open({ directory: true, multiple: false });
      if (!sel) return;
      await invoke("add_folder", { path: sel });
      await refresh();
      invoke("sync_now").then(refresh);
    } catch (e) {
      console.error("add_folder failed", e);
    }
  });
  $("btn-sync").addEventListener("click", onSyncNow);
  $("btn-whole-disk").addEventListener("click", onWholeDiskOpen);
  $("btn-wd-cancel").addEventListener("click", () => $("wd-overlay").classList.add("hidden"));
  $("btn-wd-confirm").addEventListener("click", onWholeDiskConfirm);
  $("btn-support").addEventListener("click", async () => {
    const m = $("diag-msg");
    m.classList.remove("hidden");
    m.textContent = "Готовлю обращение…";
    try {
      // тихо приложить журнал (без токена) и открыть бота поддержки
      await invoke("send_diagnostics");
      m.textContent = "✓ Открываю окно поддержки — опиши там свою проблему.";
    } catch (e) {
      // фолбэк: просто открыть бота, без журнала
      invoke("open_support").catch(() => {});
      m.textContent = "Открыл поддержку (журнал не приложился: " + String(e) + ").";
    }
  });
  $("foot-brand").addEventListener("click", () => {
    invoke("open_download", { url: "https://stereosam.ru" }).catch((e) =>
      console.error("open site failed", e)
    );
  });
  $("btn-logout").addEventListener("click", async () => {
    try {
      await invoke("logout");
    } catch (e) {
      console.error("logout failed", e);
    }
    await refresh();
  });
  $("btn-checkupd").addEventListener("click", () => checkUpdate(true));

  // Клик по чипу «Free» в футере → тариф.
  $("tier-chip").addEventListener("click", () => {
    if (cur.authed && !cur.pro) openTariff();
  });

  // «🔑 Ввести ключ» в шапке → окно ввода токена (минимум).
  $("btn-key").addEventListener("click", () => openKey());

  // Диалог «2-я папка за подписку»
  $("btn-ch-close").addEventListener("click", () => $("channel-overlay").classList.add("hidden"));
  $("btn-sub-channel").addEventListener("click", () => {
    invoke("open_download", { url: "https://t.me/i_stereo_ai" }).catch((e) => console.error(e));
  });
  // ввод токена — в едином окне «Ключ» (не дублируем поле здесь)
  $("btn-ch-key").addEventListener("click", () => {
    $("channel-overlay").classList.add("hidden");
    openKey();
  });

  // Диалог тарифа
  $("btn-tariff-close").addEventListener("click", () => $("tariff-overlay").classList.add("hidden"));
  $("btn-subscribe").addEventListener("click", () => {
    invoke("open_download", { url: "https://t.me/i_stereo_ai" }).catch((e) => console.error(e));
  });
  $("btn-buy").addEventListener("click", () => {
    invoke("open_download", { url: "https://t.me/stereo_sync_bot?start=buy" }).catch((e) =>
      console.error("open bot failed", e)
    );
  });
  $("btn-open-key").addEventListener("click", () => {
    $("tariff-overlay").classList.add("hidden");
    openKey();
  });

  // Founder-баннер: забрать за подписку / купить / позже
  const founderClose = () => {
    $("founder-overlay").classList.add("hidden");
    invoke("founder_dismiss").catch(() => {});
  };
  $("btn-founder-sub").addEventListener("click", () => {
    // Один клик: привязать (early) -> бот создаст токен+пометит early и предложит подписку.
    invoke("bind_telegram", { early: true }).catch(() => {});
    founderClose();
    bindPoll();
  });
  $("btn-founder-buy").addEventListener("click", () => {
    invoke("open_download", { url: "https://t.me/stereo_sync_bot?start=buy" }).catch(() => {});
    founderClose();
  });
  $("btn-founder-later").addEventListener("click", founderClose);

  // Окно «Ключ»: поле + Применить + Получить ключ
  $("btn-kd-close").addEventListener("click", () => $("key-overlay").classList.add("hidden"));
  $("btn-kd-manual").addEventListener("click", () => $("kd-manual").classList.toggle("hidden"));
  $("btn-kd-reset").addEventListener("click", async () => {
    await invoke("clear_token").catch((e) => console.error(e));
    await refresh();
    openKey();
  });
  $("btn-kd-bind").addEventListener("click", () => {
    invoke("bind_telegram", { early: false }).catch((e) => console.error(e));
    $("kd-wait").classList.remove("hidden");
    bindPoll();
  });
  $("btn-kd-get").addEventListener("click", () => {
    invoke("open_download", { url: "https://t.me/stereo_sync_bot?start=app" }).catch((e) => console.error(e));
  });
  $("btn-kd-apply").addEventListener("click", async () => {
    const token = $("kd-input").value.trim();
    const err = $("kd-err");
    err.classList.add("hidden");
    if (!token) return;
    try {
      await invoke("set_token", { token });
      $("key-overlay").classList.add("hidden");
      $("kd-input").value = "";
      await refresh();
    } catch (e) {
      err.textContent = String(e);
      err.classList.remove("hidden");
    }
  });

  $("t-pause").addEventListener("change", async (e) => {
    await invoke("set_paused", { paused: e.target.checked });
    refresh();
  });
  $("t-autostart").addEventListener("change", async (e) => {
    try {
      await invoke("set_autostart", { enable: e.target.checked });
    } catch (err) {
      console.error(err);
    }
    refresh();
  });
  $("t-follow-links").addEventListener("change", async (e) => {
    // выключение — просто снять, без вопросов
    if (!e.target.checked) {
      try { await invoke("set_follow_links", { on: false }); } catch (err) { console.error(err); }
      refresh();
      return;
    }
    const subscribed = cur.pro || (cur.max_folders || 1) >= 2;
    if (!subscribed) {
      // не подписан: не давим замком — предлагаем подписаться, не хочет — откат
      e.target.checked = false;
      const ok = await dialog.ask(
        "Следовать по ссылкам (симлинки) — рискованно: содержимое за ссылками начнёт синхронизироваться (возможны петли/дубли; как страховка — корзина).\n\nФункция открывается по подписке на наш канал — бесплатно. Подписаться?",
        { title: "Симлинки — по подписке", kind: "warning", okLabel: "Подписаться", cancelLabel: "Отмена" }
      );
      if (ok) invoke("open_download", { url: "https://t.me/i_stereo_ai" }).catch(() => {});
      return;
    }
    // подписан/Pro — только предупреждение об опасности
    const ok = await dialog.ask(
      "Следовать по ссылкам — это ОПАСНО.\n\nСодержимое за симлинками начнёт синхронизироваться. Удаление ИЛИ перезапись в облаке может ИЗМЕНИТЬ или УДАЛИТЬ реальные файлы ВНЕ папки синка — те, на которые ведут ссылки.\n\nСтраховки: удаления уходят в локальную корзину (не стираются сразу), а массовое удаление (>25% файлов) блокируется. Но риск для файлов вне папки остаётся.\n\nВключай, только если понимаешь, что делаешь. Продолжить?",
      { title: "Осторожно — симлинки", kind: "warning", okLabel: "Включить", cancelLabel: "Отмена" }
    );
    if (!ok) { e.target.checked = false; return; }
    try {
      await invoke("set_follow_links", { on: true });
    } catch (err) {
      e.target.checked = false;
      console.error("set_follow_links failed", err);
    }
    refresh();
  });
  // «Открыть корзину» → локальная папка trash в Проводнике
  $("btn-open-trash").addEventListener("click", () => {
    invoke("open_trash").catch((e) => console.error("open_trash failed", e));
  });
  // «Очистить корзину» → удалить содержимое (с подтверждением)
  $("btn-clear-trash").addEventListener("click", async () => {
    const ok = await dialog.ask(
      "Очистить корзину симлинков?\n\nВсё, что в ней лежит (удалённые/перезаписанные файлы), будет стёрто безвозвратно — восстановить будет нельзя.",
      { title: "STEREO Sync", kind: "warning", okLabel: "Очистить", cancelLabel: "Отмена" }
    );
    if (!ok) return;
    try { await invoke("empty_trash"); } catch (e) { console.error("empty_trash failed", e); }
    refresh();
  });
  // ⚠ у симлинков → статья о рисках (не переключая тумблер)
  $("fl-info").addEventListener("click", (e) => {
    e.preventDefault();
    e.stopPropagation();
    invoke("open_download", { url: "https://review.stereosam.ru/simlinki" }).catch((err) =>
      console.error("open fl-info failed", err)
    );
  });

  const startPolling = () => {
    if (!pollTimer) pollTimer = setInterval(refresh, 4000);
  };
  const stopPolling = () => {
    if (pollTimer) {
      clearInterval(pollTimer);
      pollTimer = null;
    }
  };
  // Когда окно скрыто в трей/свёрнуто — прекращаем опрос (лишний CPU/IPC часами).
  document.addEventListener("visibilitychange", () => {
    if (document.hidden) {
      stopPolling();
    } else {
      // вернулись к окну (напр. после подписки/«Забрать Pro» в боте) — перезапросить лицензию,
      // чтобы смена тарифа подхватилась без перезапуска.
      invoke("refresh_license").catch(() => {});
      refresh();
      startPolling();
    }
  });

  // Апдейт скачался в фон (периодическая проверка/старт) → показать кнопку установки.
  listen("update_ready", (e) => showUpdateReady(e.payload));

  refresh();
  startPolling();
  checkUpdate(false);
});
