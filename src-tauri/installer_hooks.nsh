; Кастомные NSIS-хуки удаления для Stereo Disk Sync.
; Подключается через tauri.conf.json -> bundle.windows.nsis.installerHooks.
;
; Зачем нужно (чего НЕ делает стоковый деинсталлятор Tauri/NSIS):
;   1. Папка %APPDATA%\ru.stereosam.disksync с rclone.conf (OAuth-токен Яндекса
;      в открытом виде!), settings.json и sync.log стоковый деинсталлятор удаляет
;      ТОЛЬКО если пользователь вручную поставит галку "Delete app data"
;      (по умолчанию она снята) -> токен остаётся на диске. Здесь чистим всегда.
;   2. Запись автозапуска в HKCU\...\Run "Stereo Disk Sync" стоковый удаляет,
;      но НЕ трогает парную запись в StartupApproved\Run (Task Manager override),
;      которую тоже создаёт tauri-plugin-autostart (crate auto-launch). Чистим обе.
;
; Имя значения автозапуска = "Stereo Disk Sync":
;   tauri-plugin-autostart инициализирован Builder::new() без .app_name(),
;   поэтому app_name = app.package_info().name, а в Tauri 2 это productName из
;   конфига = "Stereo Disk Sync" (подтверждено исходниками плагина, crate
;   auto-launch 0.5.0 и tauri-codegen). Это же значение использует и стоковый
;   деинсталлятор (DeleteRegValue ... "${PRODUCTNAME}").

!macro NSIS_HOOK_PREINSTALL
  ; Блокируем установку на 32-разрядной Windows: приложение собрано под x64,
  ; на x86 не запустится (Windows выдаёт «не та версия»). Тикет от Win7/32-бит юзера 11.06.2026.
  ; ${RunningX64} и LogicLib доступны — Tauri-шаблон installer.nsi включает x64.nsh + LogicLib.nsh до хуков.
  ${IfNot} ${RunningX64}
    MessageBox MB_OK|MB_ICONSTOP "Stereo Disk Sync требует 64-разрядную Windows 10 или 11.$\r$\nНа 32-разрядной системе приложение не запустится.$\r$\nДля Windows 7 / 32-бит есть облегчённая версия — напишите в поддержку."
    Quit
  ${EndIf}

  ; --- Остановить запущенную СТАРУЮ версию перед копированием файлов ---
  ; Установка ПОВЕРХ работающего приложения падала: старый yadisk_sync_app.exe и его
  ; дочерний rclone.exe держат файлы (сам exe + binaries\rclone.exe) -> NSIS не может
  ; перезаписать -> "ошибка обновления, нажмите Пропустить"; а если стояла галка
  ; "запустить после установки" -> в процессах оставался ВТОРОЙ rclone (старый не убит).
  ; Тикет пользователя 19.07.2026 (T-08 / задача 24-43). Убиваем приложение и ТОЛЬКО НАШ rclone
  ; (матч по ru.stereosam.disksync в командной строке, как kill_orphan_rclone в lib.rs —
  ; чужой rclone пользователя не трогаем).
  nsExec::Exec 'taskkill /F /IM yadisk_sync_app.exe'
  Pop $0
  nsExec::Exec 'powershell -NoProfile -NonInteractive -Command "Get-CimInstance Win32_Process | Where-Object { $$_.Name -eq $\'rclone.exe$\' -and $$_.CommandLine -like $\'*ru.stereosam.disksync*$\' } | ForEach-Object { Stop-Process -Id $$_.ProcessId -Force -ErrorAction SilentlyContinue }"'
  Pop $0
  ; Дать Windows освободить хэндлы файлов перед перезаписью.
  Sleep 1500

  ; --- Миграция со старого имени "Stereo Disk Sync" -> "STEREO Sync" (v0.2.9) ---
  ; productName сменился, поэтому НОВЫЙ установщик кладёт всё под новым именем
  ; ("STEREO Sync"), а старая установка (папка/ярлык/автозапуск/uninstall-ключ —
  ; все с именем "Stereo Disk Sync") осиротела бы: дубль в Пуске и ВТОРОЙ автозапуск.
  ; Чистим старые артефакты СТРОГО по старому имени. НЕ трогаем
  ; %APPDATA%\ru.stereosam.disksync (токен/настройки — вход и папка сохраняются) и
  ; НЕ запускаем старый uninstall.exe (его POSTUNINSTALL стёр бы токен).
  ; Идемпотентно: на чистой установке / повторных апдейтах — просто no-op.
  SetShellVarContext current
  ; Перенести состояние автозапуска: crate auto-launch ПИШЕТ значение в Run при
  ; включении и УДАЛЯЕТ его при выключении -> наличие старого значения = автозапуск был ВКЛ.
  ; Если был ВКЛ — создаём значение под новым именем на новый путь; иначе автозапуск
  ; молча пропал бы (app на старте его не форсит: флаг autostart_set у существующих юзеров уже true).
  ClearErrors
  ReadRegStr $0 HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "Stereo Disk Sync"
  ${If} $0 != ""
    WriteRegStr HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "STEREO Sync" '"$LOCALAPPDATA\STEREO Sync\yadisk_sync_app.exe" --minimized'
  ${EndIf}
  ; Снести старые артефакты имени "Stereo Disk Sync".
  DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "Stereo Disk Sync"
  DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run" "Stereo Disk Sync"
  DeleteRegKey   HKCU "Software\Microsoft\Windows\CurrentVersion\Uninstall\Stereo Disk Sync"
  Delete "$SMPROGRAMS\Stereo Disk Sync.lnk"
  Delete "$DESKTOP\Stereo Disk Sync.lnk"
  RMDir /r "$LOCALAPPDATA\Stereo Disk Sync"
!macroend

!macro NSIS_HOOK_POSTUNINSTALL
  ; --- 1. Данные приложения (токен/настройки/лог) ---
  ; app_config_dir() на Windows = %APPDATA%\<identifier> = %APPDATA%\ru.stereosam.disksync
  SetShellVarContext current
  RMDir /r "$APPDATA\${BUNDLEID}"

  ; --- 2. Автозапуск: основная запись в Run ---
  DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "${PRODUCTNAME}"

  ; --- 3. Автозапуск: парная запись Task Manager override (StartupApproved\Run) ---
  ; Её создаёт auto-launch при enable(); стоковый деинсталлятор её не удаляет.
  DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run" "${PRODUCTNAME}"
!macroend
