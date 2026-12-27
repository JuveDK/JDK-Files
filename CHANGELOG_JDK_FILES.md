# Changelog — JDK-Files (basado en RustyFiles)

Registro consolidado de todas las funcionalidades, optimizaciones, endurecimiento de privacidad y correcciones implementadas sobre la base de **RustyFiles `v1.3.1-beta.1`** (commit `66d8849`).

---

## Versión `1.3.1-jdk.3` (2026-12-27)

### Visores Multimedia, Notificaciones, HUD Radial y Limpieza
- **Visores multimedia multi-instancia e integración con barra de tareas y panel derecho** (`look/mod.rs`, `look/window.rs`, `preview.rs`, `workspace.rs`, `ctx_menu.rs`, `rf-win/src/window.rs`):
  - Abrir múltiples imágenes/audios/videos desde la vista previa del menú contextual crea ventanas independientes en cascada sin cerrar ni colgar la reproducción activa ni causar `RefCell already borrowed`.
  - Minimizar visores los envía limpiamente a la barra de tareas/Dock (`WS_EX_APPWINDOW`) y muestra la tarjeta **Visores (N)** en el panel lateral derecho (sin solapamiento de texto) con restauración/cierre en 1 clic.
  - Doble clic instantáneo con `open_packaged_alone = true` por defecto (sin pantalla blanca en Fotos).
- **Notificaciones sin duplicados de Windows y popup limpio** (`rf-win/src/toasts/mute.rs`, `notif_banner.rs`, `notif_view.rs`):
  - Silencio estricto mediante `Microsoft.QuietHoursProfile.AlarmsOnly` serializado + guardián WNF anti-drift (`NtQueryWnfStateData`, ~2 µs) + botón *No molestar* aislado para JDK-Files.
  - Retirado el botón «Limpiar grupo» del popup flotante (conservado exclusivamente en el historial de notificaciones).
- **HUD Radial (colores y animaciones reparadas)** (`radial_settings_ui.rs`, `radial_menu.rs`, `dock/control.rs`):
  - Paleta de **Color del fondo del HUD** renovada con 11 colores visibles y marca `✓`.
  - Bucle de animación de apertura/cierre inverso corregido en GPUI con `window.on_next_frame` + `cx.notify()`, `strip_square_frame` movido fuera de `cx.defer`, y sincronización en vivo de todos los ajustes `radial_*` y `dock_minimize_flight` hacia el Dock.
- **Retiro temporal del efecto de fractura de vidrio** (`shatter.rs` y `shatter_mesh.rs` eliminados):
  - Eliminados el overlay y ajustes de fractura de vidrio por inestabilidad visual; se conserva únicamente el temporizador del sistema de `1 ms` (`timeBeginPeriod(1)`) y el detector de juegos en pantalla completa en `crates/rf-win/src/dock/game_timer.rs` para mantener la fluidez en juegos (p. ej. Dota 2) sin ahorro profundo de CPU/GPU.

---

## Versión `1.3.1-jdk.2` (2026-12-27)

### Switches Granulares de Privacidad y Accesos a Internet
- **Nuevo módulo de política de red atómica (`crates/rf-win/src/net_policy.rs`)**:
  - 6 compuertas lock-free (`AtomicBool`) sincronizadas automáticamente entre el proceso principal y el proceso del Dock (`Settings::apply_side_effects` + `dock::control::Keys::net_policy`), sin necesidad de reiniciar la aplicación.
- **Panel *Privacidad y accesos a internet* en Configuración → Acerca de (`settings_view.rs`, `settings.rs`, `settings_reset.rs`)**:
  - **Complementos (*Add-ons*)** (`net_allow_addons`, por defecto **ON**): controla catálogo, descargas verificadas por SHA-256 y apertura de enlaces de código fuente (`rf_win::shell::open_addon_url`).
  - **Clima en el Dock (Open-Meteo)** (`net_allow_weather`, por defecto **OFF**): restaura WinHTTP RAII en `weather.rs` y la tarjeta de ubicación en `dock/weather_card.rs` solo cuando está activo.
  - **Calendarios remotos (`webcal://` / `.ics`)** (`net_allow_calendars`, por defecto **OFF**): conserva caché `.ics` local y habilita descarga periódica (`cal_feed.rs`, `weather::http_get_calendar`) únicamente con el switch activo.
  - **Tienda remota de temas (`themes.json`)** (`net_allow_themes_market`, por defecto **OFF**): interruptor en *Acerca de* y tarjeta 1-clic en *Complementos* (`themes_market.rs`, `addons_page.rs`).
  - **Ferry (LAN mDNS / QUIC)** (`net_allow_ferry`, por defecto **OFF**): compuerta atómica en `rf-nearby/src/lib.rs` y tarjeta 1-clic en `ferry.rs`.
  - **Enlaces externos y búsqueda web** (`net_allow_external_links`, por defecto **OFF**): controla `shell.rs`, `quick_search.rs` (incluyendo fila de búsqueda web) y `rtl_markdown.rs`.
- **Auto-actualizaciones y telemetría**: permanecen **deshabilitadas permanentemente** (`installer.rs`, `package.rs`, `bench_view.rs`) para impedir que releases upstream sobrescriban JDK-Files.
- **Verificación**: `asmlint_scan` en hunks modificados (`E=0, S=0, W=0`), `rf-win` (`net_policy` + `weather`: `31/31` OK), `rf-nearby` OK y despliegue atómico en vivo.

---

## Versión `1.3.1-jdk.1` (2026-12-26)

### Privacidad y Endurecimiento de Red (Solo Complementos con Internet)
- **Eliminación completa de código de red/telemetría no deseado** (auditado con `app-network-auditor`: **0 telemetrías**):
  - `crates/rf-win/src/weather.rs`: eliminado el cliente WinHTTP (`_http_get_limited_disabled`) y las conexiones a Open-Meteo.
  - `crates/rf-app/src/dock/cal_feed.rs`: eliminado el hilo de sondeo remoto de calendarios cada 30 min (`rf-calendar-feed`).
  - `crates/rf-app/src/installer.rs` y `settings_view.rs`: eliminadas las consultas a GitHub Releases (`api.github.com`), Velopack auto-update, Microsoft Store, tarjetas de actualización, enlaces de donaciones (`buymeacoffee`) y redes externas.
  - `crates/rf-app/src/themes_market.rs`: bloqueadas las descargas remotas de `themes.json`.
  - `crates/rf-app/src/bench_view.rs`, `quick_search.rs`, `ferry.rs`, `rf-nearby/src/lib.rs`, `rf-win/src/shell.rs` y `vendor/rf-gpui`: neutralizados reportes `/api/r`, búsquedas web, mDNS/QUIC y apertura externa de enlaces no autorizados.
- **Única excepción conservada — Complementos (*Add-ons*)**:
  - `crates/rf-app/src/addons.rs` y `addons_page.rs` conservan acceso a internet bajo demanda para listar, descargar (con verificación SHA-256) y abrir el repositorio fuente de cada complemento al hacer clic.

### Menú Inicio de Windows 11 (`start2.bin`), Grupos y Densidad Configurable
- **Decodificador nativo read-only de `start2.bin`** (`crates/rf-win/src/dock/win_start_import.rs`):
  - Descifra el archivo de pines reales de Windows 11 con MT19937 + Win32 CNG (`BCryptDecrypt` AES-256-CBC) sin crates criptográficos adicionales.
  - Importa **todos los accesos fijados y todos los grupos/carpetas** (47/47 coincidencias exactas en pruebas reales, 10 grupos completos), eliminando el antiguo tope `SEED_MAX = 24` que solo leía la barra de tareas.
  - Asigna nombres distintos (`Carpeta`, `Carpeta 2`, …) a carpetas sin nombre de Windows 11 para impedir que se fusionen entre sí, conservando además los accesos propios agregados en JDK-Files.
- **Densidad y columnas configurables** (`startpage.rs`, `settings.rs`, `settings_reset.rs`, `dock_page.rs`, `start_home.rs`, `control.rs`):
  - `dock_start_pin_layout`: `Automático (según Windows Start_Layout)`, `Más anclajes (4+ filas)`, `Equilibrado (3 filas)`, `Más recomendaciones (2 filas)` y `Máximo de anclajes (hasta 8 filas)`.
  - `dock_start_cols`: `Automático (según tamaño)` o fijo de `6` a `10` columnas.
  - Botón **Importar desde Windows** en **Configuración → Dock → Isla izquierda** con recarga automática entre procesos vía seguimiento de `mtime` en `start-pins.json`.
  - Escalado proporcional en los 6 niveles de tamaño (`70 %`–`145 %`).

### Notificaciones Flotantes Simultáneas y Perimetrales
- **Piscina multi-banner inmediata** (`crates/rf-app/src/dock/notif_banner.rs`, `crates/rf-win/src/dock/banner_snap.rs`):
  - Eliminada la espera por expiración de la notificación anterior: las nuevas notificaciones aparecen al instante hasta un máximo de **5 visibles simultáneas** (tope de cobertura del `24 %` de la pantalla).
  - En bordes izquierdo/derecho se apilan inmediatamente debajo de la anterior (o hacia arriba en esquina inferior); en bordes superior/inferior se distribuyen horizontalmente y rodean el perímetro por los lados sin invadir el centro.
  - Corregida condición de carrera en `release_slots` al reutilizar ranuras sincrónicamente.
- **Tamaño variable y sonido garantizado**:
  - Dimensionamiento dinámico (`368–460 px` × `108–480 px`) que acomoda títulos en mayúsculas, emojis, texto largo y botones de acción XML sin recortes.
  - Reproducción directa del sonido WAV de notificaciones configurado en el registro de Windows (`PlaySoundW`) incluso bajo *Asistente de concentración* (`PriorityOnly`).
  - Arrastre magnético libre (`Alt + clic izquierdo`), limpieza de grupos completos y panel de historial duplicado en altura (`380–1200 px`).

### Menú Contextual HUD Radial y Menú Clásico Unificado
- **HUD Radial personalizable** (`crates/rf-core/src/radial.rs`, `crates/rf-app/src/radial_menu.rs`, `radial_settings_ui.rs`, `crates/rf-win/src/dock/radial_trigger.rs`):
  - Hasta 36 iconos en anillos concéntricos + **modo abanico automático** cerca de bordes/esquinas.
  - Eliminado el marco cuadrado exterior del HUD circular.
  - Control completo desde **Configuración → Menú contextual**: 4 fondos, 4 animaciones bidireccionales apertura/cierre (`ring_lock`, `zoom`, `cascade`, `off`), velocidad, escala, tamaño/cantidad de iconos, paletas, 5 estilos de iconos (incluyendo iconos 3D nativos de Windows Shell), visibilidad por acción y vista previa **Probar HUD**.
- **Menú rectangular clásico unificado** (`crates/rf-app/src/ctx_menu.rs`, `fluent_menu.rs`):
  - Eliminado *"Mostrar más opciones"*: menú único de altura fija (`440 px`) con scroll de rueda y flechas `▲` / `▼`.

### Motor Autónomo de Papelera en Silicio (`bin_silicon.rs`)
- Operaciones autónomas sobre volúmenes NTFS fijos sin `explorer.exe` (`RecycleDelete`, `RestoreFromBin`, `DeleteFromBin`).
- Kernels `AVX2` en ensamblador inline (`sum_u64_fast`, `is_ascii_utf16_fast`) verificados con `asmlint` (`0` errores), enumeración por lotes `NtQueryDirectoryFile` (`64 KB`) y borrado POSIX `NtSetInformationFile`.
- Mejora medida A/B (`N = 1,000`): listado **2.03×** más rápido (`27.19 ms`) y reciclado **1.25×** más rápido (`495.04 ms`).

### Herramientas Offline, Interfaz y Rendimiento
- **Nuevas utilidades 100 % offline**:
  - Removedor de fondo de imágenes (`bg_remove.rs`), compartir archivos en LAN con QR ISO 18004 puro (`lan_share.rs`, `lan_share_ui.rs`), inventario buscable de discos desconectados (`offline_drives.rs`) y editor rápido de texto/código con `F4` (`quick_editor.rs`).
- **Fluidez y pulido de UI**:
  - Animación de vidrio quebrado acelerada (`240 ms`), fisuras refinadas y restringida únicamente al cierre de ventanas (`shatter.rs`, `shatter_mesh.rs`).
  - Movimiento atómico del Dock con `BeginDeferWindowPos` / `EndDeferWindowPos` (`island::place_batch`) y curvas suaves (`280 ms` / `220 ms`).
  - Alineación vertical exacta 1:1 entre el panel lateral contraído (rail) y expandido (`workspace.rs`), con botón rápido junto a *Inicio*.
  - Recorte inteligente en el centro (`…`) calculado con el ancho real de la columna *Nombre* y fuentes reales GPUI (`format.rs`, `folder_view.rs`).
  - Cálculo automático configurable de tamaño de carpetas (`Limit1s`, `LowImpact`, `FullSpeed`) sin congelar el sistema (`foldersize.rs`).
  - Configuración abierta en pestaña nueva (en lugar de reemplazar la carpeta activa), skin transparente estilo Arke, previsualización real de tipografías, soporte de botones `.bat`/`.exe` y traducción completa al español.
- **Compilación GNU pura (sin MSVC)**:
  - Fork parcheado `vendor/rf-gpui/` incluido en el repositorio (reemplazo de `std::mem::DropGuard` para `rustc 1.99.1` y consolidación de recursos PE/manifiesto en `crates/rf-app/build.rs`).
  - Despliegue atómico con `deploy_bin.ps1` y metadatos PE actualizados a **JDK-Files (basado en RustyFiles)** en `crates/rf-app/rustyfiles.rc`.

### Verificación
- **Auditoría estática y dinámica de red**: `app-network-auditor` → `0` telemetrías.
- **Auditoría quirúrgica (`asmlint`)**: `E=0, S=0` en los módulos implementados (incluyendo kernels AVX2 de `bin_silicon.rs`).
- **Pruebas unitarias verificadas**:
  - `rf-win::dock::banner_snap`: `10/10` OK.
  - `rf-win::dock::{win_start_import, startpins, startpage, startdrag}`: `93/93` OK (incluyendo decodificación en vivo de `start2.bin`).
  - `rf-win::bin_silicon` + `fastrecycle` + `engine_guard`: `21/21` OK.
  - `rf-win::foldersize`: `20/20` OK; `rf-core::{format, radial}`: `8/8` OK.
