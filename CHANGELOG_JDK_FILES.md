# Changelog — JDK-Files (basado en RustyFiles)

Registro consolidado de todas las funcionalidades, optimizaciones, endurecimiento de privacidad y correcciones implementadas sobre la base de **RustyFiles `v1.3.1-beta.1`** (commit `66d8849`).

---

## Versión `1.3.1-jdk.6` (2026-12-31)

### Dock: Anclado Universal a Inicio y Reordenamiento Total por Arrastre (`0acb5c5`)
- **Anclar / Desanclar a Inicio siempre disponible desde el Dock** (`rf-win/src/apps.rs`, `rf-win/src/dock/startpins.rs`, `rf-app/src/dock/start.rs`):
  - Eliminada la restricción que ocultaba la opción cuando el Menú Inicio aún no se había abierto o cuando la app era portable (`.exe`) o un acceso directo propio (`.lnk`) fuera de `shell:AppsFolder`.
  - Soporte directo de archivos `.lnk`/`.exe` en `apps::is_direct_file`, `parsing_of`, `direct_way_of` y resolución automática en `StartView::ensure_custom_pin_apps` con icono y lanzamiento nativos.
- **Reordenamiento completo de apps en ambas islas del Dock** (`rf-win/src/dock/ownpins.rs`, `rf-app/src/dock/{own_pins.rs, left.rs, middle.rs, reorder.rs}`):
  - **Isla izquierda:** añadido reordenamiento interno completo arrastrando cualquier app antes o después de otra con línea visual de inserción, actualización optimista sin parpadeo y persistencia in-place sin asignaciones (`apply_left_order`).
  - **Isla central:** lupa congelada durante el arrastre para slots inmóviles bajo `dock_magnify = "full"`, margen vertical ampliado (`OUTSIDE = 96`), sincronización continua con el cursor, confirmación segura al soltar y comparación de estabilidad por clave de identidad (`item_identity_key`).
  - **Entre islas:** soltar una app de la isla izquierda en la central o viceversa la inserta en la posición exacta bajo el cursor (`pin_left_app_at`, `pin_middle_app_at`).

### Pestañas: Reapertura por Grupos e Historial Persistente (`63bd520`)
- **Modelo e historial persistente por grupos** (`rf-core/src/closed_tabs.rs`, `rf-app/src/closed_tabs.rs`, `workspace.rs`, `command_palette.rs`, `fluent_menu.rs`):
  - `Ctrl+Shift+T` reabre 1 pestaña si cerraste una individual (conservando panel dual y nombre personalizado), o **el grupo completo en orden original** si cerraste varias a la vez (*Cerrar otras*, *Cerrar izquierda/derecha*, *Cerrar todas*, *Cerrar duplicadas*, *reemplazar sesión* o *cerrar una ventana secundaria*).
  - Botón `↺` en la barra de título y en pestañas verticales que abre un desplegable en lista (independiente del HUD Radial) con grupos expandibles, tiempo relativo y opción de reabrir todo el grupo o una pestaña individual; clic medio en `↺` reabre inmediatamente el último cierre.
  - Persistido entre ventanas y reinicios en `%LOCALAPPDATA%\rustyfiles\closed_tabs.json` (máx. 25 entradas) e integrado en menú contextual de pestañas, acciones de pestaña y paleta `Ctrl+Shift+A`.

---

## Versión `1.3.1-jdk.5` (2026-12-30)

### Motor de Audio Multi-Periférico de Ultra-Baja Latencia y Mezclador Independiente (`c6b18b1` → `5d9460d`)
- **DSP de estudio AVX2/FMA + Ring Buffer Lock-Free (`rf-core/src/audio_dsp.rs`)**:
  - Escalado AVX2 (`scale_f32_into`, `scale_f32_in_place`), buffer SPSC estéreo alineado a `64 B` (`stereo_ring`), remuestreador `AsrcResampler` cúbico Hermite de 4 puntos con **AVX2 + FMA** (`hermite4_pack4_avx2_fma`), controlador PI de doble banda (`±2000 ppm` / `±8000 ppm`) y rampas anti-click de `4 ms`.
- **Sincronización imperceptible entre periféricos (`rf-win/src/audio_mirror.rs`, `rf-player/src/{audio_out.rs, player.rs}`)**:
  - `IAudioClient3::InitializeSharedAudioStream` en periodo mínimo del dispositivo (`~2.67–5.33 ms` en HD Audio), prioridad **MMCSS `"Pro Audio"`**, arranque sincronizado captura/render (`render_ready`), techo de espera `2 ms` en Process Loopback, objetivo ASRC `11 ms` (`~6 ms` retardo real) y phase-lock en vivo (`~0–2 ms`) en `rf-player`.
- **Control independiente por periférico y cero duplicados (`dock/{control_centre.rs, cc_model.rs}`, `rf-win/src/appvolume.rs`)**:
  - Cada app con 2+ periféricos activos despliega sliders independientes `[icono + periférico + silencio + volumen + %]` por salida.
  - Eliminadas las sesiones duplicadas de `rustyfiles` mediante `MIRROR_DISPLAY_TAG`, `SetGroupingParam` explícito y filtrado de sesiones espejo/sin nombre del propio PID.

### Barra de Direcciones y Notificaciones Inteligentes (`106ffc4`, `56b0f93`)
- **Barra de direcciones estilo Windows (`workspace.rs`, `text_menu.rs`, `fluent_menu.rs`, `radial_menu.rs`)**:
  - Clic derecho en la barra de direcciones o breadcrumb auto-selecciona toda la ruta y conserva la selección intacta bajo el HUD Radial para copiar/cortar/pegar directamente; protección de `500 ms` contra colapso por doble clic.
- **Notificaciones con COM `ToastActivator` y targeting multi-ventana (`rf-win/src/toasts/activate.rs`)**:
  - Clic en un globo redirige a la ventana/proyecto exacto dentro de apps multi-ventana (p. ej. proyectos simultáneos en Antigravity o editores).

---

## Versión `1.3.1-jdk.4` (2026-12-28 — 2026-12-29)

### Aura de Contorno en Dock, Mezclador Multi-Periférico Inicial y Menú Inicio Instantáneo (`a692d4f` → `85f3a36`)
- **Aura adaptable por silueta (`dock/icon_aura.rs`, `dock/middle.rs`, `dock/left.rs`, `dock_page.rs`)**:
  - Aura de color opuesto al fondo real siguiendo la silueta exacta de cada icono de la barra de tareas, configurable en Ajustes, con `SetWindowRgn` y padding expandido para evitar recortes cuadrados durante la magnificación.
- **Mezclador por columnas y toggles 1-clic (`dock/control_centre.rs`, `rf-win/src/appvolume.rs`)**:
  - Crecimiento hacia arriba para listar todas las apps, columnas por periférico, soporte multi-PID, deduplicación de sesiones fantasma y tooltip de `1 s` con el nombre de cada app en el Dock.
- **Menú Inicio instantáneo (`dock/start.rs`)**:
  - Pre-calentamiento en segundo plano, decodificación de iconos en lote, recomendaciones sin parpadeo y despliegue más ágil.
- **HUD Radial clic medio (`radial_trigger.rs`, `radial_menu.rs`, `middle.rs`)**:
  - Disparador de clic medio limitado exclusivamente al escritorio para no interferir con acciones propias de apps, y corrección de búsqueda de iconos de la barra de tareas.

---

## Versión `1.3.1-jdk.3` (2026-12-27)

### Visores Multimedia, Notificaciones, HUD Radial y Limpieza (`2cad035` → `a1023ac`)
- **Visores multimedia multi-instancia e integración con barra de tareas y panel derecho** (`look/mod.rs`, `look/window.rs`, `preview.rs`, `workspace.rs`, `ctx_menu.rs`, `rf-win/src/window.rs`):
  - Múltiples ventanas independientes en cascada para imágenes/audios/videos sin colgar la reproducción activa ni provocar `RefCell already borrowed`.
  - Minimización a barra de tareas/Dock (`WS_EX_APPWINDOW`), tarjeta **Visores abiertos (N)** sin solapamiento en el panel derecho y doble clic instantáneo (`open_packaged_alone = true`).
- **Notificaciones sin duplicados de Windows y popup limpio** (`rf-win/src/toasts/mute.rs`, `notif_banner.rs`, `notif_view.rs`):
  - Silencio estricto `AlarmsOnly` + guardián WNF anti-drift (`~2 µs`) + botón *No molestar* aislado; retirado el botón «Limpiar» de los popups (solo en historial).
- **HUD Radial reparado** (`radial_settings_ui.rs`, `radial_menu.rs`, `dock/control.rs`):
  - 11 colores visibles en selector de fondo del HUD, bucle de animación GPUI reparado (`on_next_frame` + `cx.notify`) y sincronización en vivo con el Dock.
- **Retiro del efecto de fractura de vidrio** (`shatter.rs` y `shatter_mesh.rs` eliminados):
  - Se conserva únicamente `game_timer.rs` (`timeBeginPeriod(1)` + detector de juegos en pantalla completa) para mantener el rendimiento en juegos (p. ej. Dota 2) sin ahorro profundo de CPU/GPU.

---

## Versión `1.3.1-jdk.2` (2026-12-27)

### Switches Granulares de Privacidad y Accesos a Internet (`86364f0`)
- **Política de red atómica (`crates/rf-win/src/net_policy.rs`)** con 6 switches individuales en **Configuración → Acerca de**: `net_allow_addons` (ON), `net_allow_weather` (OFF), `net_allow_calendars` (OFF), `net_allow_themes_market` (OFF), `net_allow_ferry` (OFF) y `net_allow_external_links` (OFF), sincronizados en vivo con el Dock. Auto-actualizaciones y telemetría permanecen eliminadas permanentemente.

---

## Versión `1.3.1-jdk.1` (2026-12-26)

### Fundación JDK-Files (`41ecadf`, `792ce31`)
- Endurecimiento de privacidad (0 telemetrías verificadas, solo complementos con internet por defecto).
- Decodificador read-only de `start2.bin` de Windows 11 (CNG AES-256-CBC + MT19937) con importación completa de apps y grupos + densidad y columnas configurables.
- Piscina simultánea de hasta 5 notificaciones perimetrales con tamaño variable y sonido WAV garantizado.
- HUD contextual radial (hasta 36 acciones + abanico en esquinas) y menú clásico unificado con scroll (`440 px`).
- Motor autónomo de papelera en silicio NTFS (`bin_silicon.rs`: AVX2 ASM + NT API → listado 2.03×, reciclado 1.25×).
- Suite offline (`bg_remove.rs`, `lan_share.rs` + QR, `offline_drives.rs`, `quick_editor.rs` F4), Dock atómico `BeginDeferWindowPos`, panel lateral 1:1, recorte `…` medido por GPUI, tamaños automáticos de carpeta, compilación GNU pura sin MSVC (`vendor/rf-gpui`) y traducción completa al español.

---

## Verificación Acumulada (`0acb5c5`)
- **Auditoría estática de código y ensamblador**: `0` errores, `0` advertencias de seguridad y `0` problemas de rendimiento en todos los módulos modificados.
- **Auditoría de red**: `0` telemetrías.
- **Pruebas unitarias clave verificadas**:
  - `rf-core::audio_dsp`: `6/6` OK · `rf-core::closed_tabs`: `5/5` OK · `rf-core::{format, radial}`: `8/8` OK.
  - `rf-win::audio_mirror`: `1/1` OK (Process Loopback real en Windows 11).
  - `rf-win::dock::{startpins, ownpins, win_start_import, startpage, startdrag, banner_snap}`: todos OK.
  - `rf-win::{bin_silicon, fastrecycle, engine_guard, foldersize, net_policy, weather}`: todos OK.
