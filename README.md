# JDK-Files

**Gestor de archivos, Dock, Menú Inicio, mezclador de audio multi-periférico y suite de escritorio de alto rendimiento para Windows 11 — escrito en Rust + GPUI.**

> **Origen y atribución:** **JDK-Files** es un fork personalizado, endurecido y optimizado basado en **[RustyFiles](https://github.com/gelenmedya/rustyfiles)** (`v1.3.1-beta.1`, commit `66d8849`, licencia MIT) creado por *Gelen Medya*. Conserva la base ultrarrápida de RustyFiles y añade endurecimiento estricto de red sin telemetría, motor de audio multi-periférico AVX2/FMA de ultra-baja latencia, motor autónomo de papelera en silicio (AVX2 + NT API), importador nativo de grupos del Menú Inicio de Windows 11 (`start2.bin`), notificaciones simultáneas perimetrales con targeting inteligente multi-ventana, historial de pestañas cerradas por grupos, aura de contorno en el Dock, HUD contextual radial totalmente configurable y utilidades 100 % offline.

---

## Tabla de Contenidos

1. [Privacidad y Política de Red](#privacidad-y-política-de-red)
2. [Novedades y Optimizaciones de JDK-Files](#novedades-y-optimizaciones-de-jdk-files)
3. [Mapa de Módulos Personalizados](#mapa-de-módulos-personalizados)
4. [Compilación y Despliegue (Toolchain GNU sin MSVC)](#compilación-y-despliegue-toolchain-gnu-sin-msvc)
5. [Documentación Relacionada](#documentación-relacionada)
6. [Licencia y Créditos](#licencia-y-créditos)

---

## Privacidad y Política de Red

Auditado estática y dinámicamente (**0 telemetrías detectadas**). Todas las funciones funcionales con red se controlan con **6 interruptores individuales** en **Configuración → Acerca de → Privacidad y accesos a internet** (compuertas atómicas lock-free en `crates/rf-win/src/net_policy.rs`, sincronizadas al instante con el Dock). Consulta [PRIVACY.md](PRIVACY.md) para el detalle completo.

| Subsistema / Conexión | Por defecto | Control en Configuración | Detalle |
|---|---|---|---|
| **Complementos (*Add-ons*)** | **ON** | `net_allow_addons` | Bajo demanda (`addons.rs`, `addons_page.rs`, `shell::open_addon_url`): consulta catálogo oficial, verifica paquetes por SHA-256 y abre su repositorio fuente al hacer clic. |
| **Clima en el Dock (Open-Meteo)** | **OFF** | `net_allow_weather` | 0 tráfico cuando está apagado; consulta Open-Meteo al activarlo (`weather.rs`, `dock/weather_card.rs`). |
| **Calendarios remotos (`webcal://` / `.ics`)** | **OFF** | `net_allow_calendars` | Solo caché local cuando está apagado; descarga periódica bajo demanda al activarlo (`dock/cal_feed.rs`, `weather::http_get_calendar`). |
| **Tienda remota de temas (`themes.json`)** | **OFF** | `net_allow_themes_market` | Desactivada por defecto; interruptor 1-clic en *Acerca de* y en *Complementos* (`themes_market.rs`, `addons_page.rs`). |
| **Ferry (LAN mDNS / QUIC)** | **OFF** | `net_allow_ferry` | Bloqueado por defecto (`rf-nearby/src/lib.rs`, `ferry.rs`); interruptor 1-clic para activar transferencia cifrada en red local. |
| **Enlaces externos y búsqueda web** | **OFF** | `net_allow_external_links` | Bloquea aperturas externas y búsqueda web (`shell.rs`, `quick_search.rs`, `rtl_markdown.rs`) hasta que el usuario lo active. |
| **Compartir por LAN + QR** | **Solo LAN** | *(Offline)* | Servidor HTTP efímero en interfaz local (`crates/rf-win/src/lan_share.rs`) con QR puro en Rust; nunca sale a internet. |
| **Auto-actualizaciones (Velopack / GitHub / Store) y telemetría** | **Eliminado** | *(Permanente)* | Removidas permanentemente (`installer.rs`, `package.rs`, `bench_view.rs`, `vendor/rf-gpui`) para proteger esta compilación personalizada. |

---

## Novedades y Optimizaciones de JDK-Files

### 1. Motor de Audio Multi-Periférico de Ultra-Baja Latencia y Mezclador Independiente
- **DSP de estudio en Rust + AVX2/FMA (`crates/rf-core/src/audio_dsp.rs`)**:
  - Escalado vectorial AVX2 (`8×f32`), ring buffer estéreo lock-free SPSC alineado a línea de caché de `64 B` y remuestreador `AsrcResampler` cúbico Hermite de 4 puntos acelerado con **AVX2 + FMA** y controlador PI de doble banda (`±2000 ppm` estable / `±8000 ppm` catch-up transitorio) con rampas anti-click de `4 ms`.
- **Sincronización imperceptible entre periféricos (`crates/rf-win/src/audio_mirror.rs`, `rf-player/src/{audio_out.rs, player.rs}`)**:
  - Salida simultánea de cualquier aplicación hacia 2 o más dispositivos de audio (p. ej. Altavoces + Audífonos) en paralelo.
  - WASAPI `EVENTCALLBACK` con `IAudioClient3::InitializeSharedAudioStream` en periodo mínimo del driver (`~2.67–5.33 ms` en HD Audio), prioridad **MMCSS `"Pro Audio"`**, arranque sincronizado captura/render, tope de espera de `2 ms` en Process Loopback, objetivo ASRC de `11 ms` (`~6 ms` de retardo real) y enganche de fase en vivo (`~0–2 ms`) en el reproductor integrado `rf-player`.
- **Mezclador del Dock mejorado (`dock/control_centre.rs`, `dock/cc_model.rs`, `rf-win/src/appvolume.rs`)**:
  - Columnas por periférico, crecimiento vertical dinámico para listar todas las apps y sesiones de audio/video individuales.
  - **Volumen y silencio independientes por periférico** en cada app cuando reproduce en 2+ salidas simultáneas.
  - Eliminación total de filas duplicadas de `rustyfiles` al cambiar o reflejar periféricos (etiquetado `MIRROR_DISPLAY_TAG` + `SetGroupingParam` + filtrado de sesiones espejo/sin nombre del propio PID).

### 2. Pestañas Inteligentes: Reapertura por Grupos, Historial Persistente y Barra de Direcciones
- **Volver a abrir pestaña o grupo cerrado (`crates/rf-core/src/closed_tabs.rs`, `crates/rf-app/src/closed_tabs.rs`, `workspace.rs`)**:
  - `Ctrl+Shift+T` restaura 1 pestaña si cerraste una sola (conservando panel dual y nombre personalizado), o **el grupo completo en su orden original** si cerraste un lote (*Cerrar otras*, *Cerrar a la izquierda/derecha*, *Cerrar todas*, *Cerrar duplicadas*, *reemplazar sesión* o *cerrar una ventana secundaria*).
  - **Historial persistente desplegable por grupos** (`%LOCALAPPDATA%\rustyfiles\closed_tabs.json`, hasta 25 entradas): accesible desde el botón `↺` en la barra de título y en pestañas verticales, desde el menú contextual de pestañas, desde acciones de pestaña y en la búsqueda de pestañas (`Ctrl+Shift+A`). Permite reabrir un grupo entero con 1 clic o elegir una pestaña individual dentro de cada grupo.
- **Barra de direcciones estilo Windows (`workspace.rs`, `text_menu.rs`, `fluent_menu.rs`, `radial_menu.rs`)**:
  - Clic derecho en la barra de direcciones o breadcrumb entra en edición con la ruta completa auto-seleccionada y abre el menú contextual preservando la selección (incluso con el HUD Radial activo) para copiar/cortar/pegar de inmediato; doble clic protegido contra colapso prematuro.

### 3. Dock Inteligente: Aura de Contorno, Reordenamiento Total y Anclado Universal a Inicio
- **Aura de contorno por silueta (`crates/rf-app/src/dock/icon_aura.rs`)**:
  - Halo adaptable de color opuesto al fondo real tras la transparencia que sigue la silueta exacta de cada icono de la barra de tareas, configurable desde Ajustes, con región de ventana (`SetWindowRgn`) y padding de máscara ampliados para evitar cortes cuadrados al magnificar.
- **Reordenamiento drag-and-drop completo en ambas islas (`left.rs`, `middle.rs`, `reorder.rs`, `own_pins.rs`, `rf-win/src/dock/ownpins.rs`)**:
  - Reordenamiento interno con indicador visual de inserción en la **isla izquierda** (antes/después de cualquier launcher).
  - En la **isla central**, lupa congelada durante el arrastre para slots estables, margen vertical generoso (`OUTSIDE = 96`), sincronización continua con el cursor y confirmación segura al soltar.
  - Arrastrar apps entre la isla izquierda y la central inserta exactamente en la posición bajo el cursor.
- **Anclar / Desanclar al Menú Inicio siempre disponible (`apps.rs`, `startpins.rs`, `start.rs`)**:
  - El menú contextual del Dock ofrece siempre **Anclar a Inicio** / **Desanclar de Inicio** para cualquier app lanzable —incluidas apps portables (`.exe`) y accesos directos propios (`.lnk`) que no figuran en `shell:AppsFolder`— incluso antes de abrir el Menú Inicio.
- **Fluidez y detalles del Dock**:
  - Revelación/ocultado cúbico (`280 ms` / `220 ms`) con `BeginDeferWindowPos` / `EndDeferWindowPos` (`island::place_batch`) y tooltip con nombre de app tras `1 s` de reposo.

### 4. Menú Inicio Nativo Instantáneo con Grupos de Windows 11 (`start2.bin`)
- **Pre-calentamiento y carga instantánea (`start.rs`)**: precarga del catálogo, decodificación de iconos por lotes, recomendaciones sin parpadeo y animación de despliegue veloz.
- **Decodificador nativo read-only (`crates/rf-win/src/dock/win_start_import.rs`)**: descifra `start2.bin` de Windows 11 usando Rust puro (MT19937) + Win32 CNG (`AES-256-CBC`) sin modificar el archivo del sistema.
- **Importación completa sin tope de 24 elementos**: rescata el 100 % de apps y grupos/carpetas con densidad (`Automático`, `Más anclajes`, `Equilibrado`, `Más recomendaciones`, `Máximo`) y columnas (`6`–`10`) configurables, botón manual **Importar desde Windows** y recarga automática entre procesos vía `mtime`.

### 5. Notificaciones Flotantes Simultáneas, Perimetrales y Targeting Inteligente
- **Activador universal COM `ToastActivator` + targeting multi-ventana (`crates/rf-win/src/toasts/activate.rs`)**: al hacer clic en un banner, dirige el foco al proyecto/ventana exacta (p. ej. la ventana específica de Antigravity/IDE correspondiente al aviso) en lugar de traer cualquier ventana de la app.
- **Sin esperas ni duplicados (`notif_banner.rs`, `banner_snap.rs`, `toasts/mute.rs`)**:
  - Piscina reutilizable de hasta **5 banners simultáneos** (`<= 24 %` del área de pantalla) con apilado lateral y envoltura perimetral, tamaño dinámico (`368–460 × 108–480 px`), sonido WAV garantizado vía `PlaySoundW`, imantación libre (`Alt + clic`), historial con el doble de altura (`380–1200 px`) y silencio estricto de toasts duplicados de Windows mediante `AlarmsOnly` + guardián WNF anti-drift.

### 6. Menú Contextual HUD Radial Configurable + Menú Clásico Unificado + Visores Multi-Instancia
- **HUD Radial (`radial.rs`, `radial_menu.rs`, `radial_settings_ui.rs`, `radial_trigger.rs`)**:
  - Hasta **36 acciones** en anillos concéntricos con **modo abanico automático** en bordes/esquinas, disparador de clic medio restringido al escritorio (no interfiere sobre apps), 11 fondos visibles, 4 animaciones bidireccionales, 5 estilos de iconos (incluidos iconos 3D de Windows Shell) y botón **Probar HUD**.
- **Menú rectangular clásico unificado (`ctx_menu.rs`, `fluent_menu.rs`)**: sin submenú *"Mostrar más opciones"*, altura fija (`440 px`) con scroll e indicadores `▲` / `▼`.
- **Visores multimedia multi-instancia (`look/`, `preview.rs`)**: múltiples ventanas independientes en cascada para imágenes/audio/video, minimización a la barra de tareas (`WS_EX_APPWINDOW`), tarjeta *Visores abiertos (N)* en el panel derecho y doble clic instantáneo.

### 7. Motor Autónomo de Papelera en Silicio (`bin_silicon.rs`) y Suite 100 % Offline
- **Papelera en silicio NTFS sin `explorer.exe`**: kernels **ASM x86-64 AVX2** (`sum_u64_fast`, `is_ascii_utf16_fast`), `NtQueryDirectoryFile` (`64 KB`) y borrado POSIX (`NtSetInformationFile`) → listado **2.03×** y reciclado **1.25×** más rápidos (`N = 1,000`).
- **Utilidades offline integradas**: removedor de fondo de imágenes (`bg_remove.rs`), compartir archivos por LAN + código QR puro (`lan_share.rs`, `lan_share_ui.rs`), inventario de discos desconectados (`offline_drives.rs`) y editor rápido con `F4` (`quick_editor.rs`).
- **Interfaz y rendimiento**: panel lateral con alineación vertical 1:1 rail↔expandido, recorte `…` medido por ancho real GPUI (`middle_ellipsis_measured`), cálculo automático configurable de tamaño de carpetas (`foldersize.rs`), temporizador de `1 ms` + detector de juegos en pantalla completa (`game_timer.rs`) sin ahorro profundo de CPU/GPU, y traducción completa al español.

---

## Mapa de Módulos Personalizados

| Archivo | Líneas | Responsabilidad |
|---|---:|---|
| [crates/rf-app/src/radial_menu.rs](crates/rf-app/src/radial_menu.rs) | 1,869 | Renderizado GPUI del HUD contextual radial + animaciones bidireccionales |
| [crates/rf-win/src/bin_silicon.rs](crates/rf-win/src/bin_silicon.rs) | 1,623 | Motor autónomo de Papelera en silicio (AVX2 ASM + NT API + SDDL + FIFO) |
| [crates/rf-app/src/dock/notif_banner.rs](crates/rf-app/src/dock/notif_banner.rs) | 1,309 | Piscina multi-banner simultánea, tamaño variable, arrastre Alt+clic y sonido WAV |
| [crates/rf-win/src/audio_mirror.rs](crates/rf-win/src/audio_mirror.rs) | 1,061 | Motor WASAPI Process Loopback + `IAudioClient3` min-period + MMCSS Pro Audio multi-periférico |
| [crates/rf-core/src/audio_dsp.rs](crates/rf-core/src/audio_dsp.rs) | 894 | DSP AVX2/FMA 4-point Hermite ASRC + ring buffer SPSC lock-free + rampas anti-click |
| [crates/rf-win/src/toasts/activate.rs](crates/rf-win/src/toasts/activate.rs) | 879 | Activador COM `ToastActivator` + targeting inteligente multi-ventana |
| [crates/rf-app/src/radial_settings_ui.rs](crates/rf-app/src/radial_settings_ui.rs) | 644 | Panel completo de personalización del HUD radial en Configuración |
| [crates/rf-app/src/dock/icon_aura.rs](crates/rf-app/src/dock/icon_aura.rs) | 523 | Aura adaptable de contorno por silueta de color opuesto en el Dock |
| [crates/rf-core/src/radial.rs](crates/rf-core/src/radial.rs) | 485 | Geometría radial pura y modo abanico automático en bordes/esquinas |
| [crates/rf-win/src/dock/banner_snap.rs](crates/rf-win/src/dock/banner_snap.rs) | 459 | Motor de apilado lateral/perimetral sin solapamiento + imantación a bordes |
| [crates/rf-core/src/closed_tabs.rs](crates/rf-core/src/closed_tabs.rs) | 437 | Modelo de historial de pestañas cerradas individuales y por grupos |
| [crates/rf-win/src/lan_share.rs](crates/rf-win/src/lan_share.rs) | 436 | Servidor HTTP efímero solo LAN + generador QR ISO/IEC 18004 en Rust puro |
| [crates/rf-win/src/dock/win_start_import.rs](crates/rf-win/src/dock/win_start_import.rs) | 430 | Decodificador nativo read-only de `start2.bin` (CNG AES-256-CBC) + `Start_Layout` |
| [crates/rf-win/src/toasts/xml_actions.rs](crates/rf-win/src/toasts/xml_actions.rs) | 389 | Extractor de acciones/protocolos desde XML de notificaciones de Windows |
| [crates/rf-win/src/toasts/banner.rs](crates/rf-win/src/toasts/banner.rs) | 386 | Helpers Win32 de captura, agrupación de toasts y reproducción WAV |
| [crates/rf-win/src/dock/radial_trigger.rs](crates/rf-win/src/dock/radial_trigger.rs) | 340 | Disparador global configurable para el HUD radial (restringido al escritorio) |
| [crates/rf-win/src/toasts/mute.rs](crates/rf-win/src/toasts/mute.rs) | 206 | Silencio estricto `AlarmsOnly` + guardián WNF anti-drift anti-duplicados |
| [crates/rf-win/src/offline_drives.rs](crates/rf-win/src/offline_drives.rs) | 198 | Inventario buscable de unidades externas/USB desconectadas |
| [crates/rf-win/src/bg_remove.rs](crates/rf-win/src/bg_remove.rs) | 195 | Removedor local offline de fondos de imagen (`*_nobg.png`) |
| [crates/rf-app/src/lan_share_ui.rs](crates/rf-app/src/lan_share_ui.rs) | 168 | Diálogo GPUI con vista QR para compartir archivos en LAN |
| [crates/rf-app/src/closed_tabs.rs](crates/rf-app/src/closed_tabs.rs) | 165 | Almacén compartido y persistente de pestañas y grupos cerrados (`closed_tabs.json`) |
| [crates/rf-win/src/dock/game_timer.rs](crates/rf-win/src/dock/game_timer.rs) | 125 | Temporizador de `1 ms` (`timeBeginPeriod(1)`) y detector de juegos en pantalla completa |
| [crates/rf-win/src/net_policy.rs](crates/rf-win/src/net_policy.rs) | 100 | Compuertas atómicas lock-free para los 6 switches de privacidad y acceso a red |
| [crates/rf-app/src/quick_editor.rs](crates/rf-app/src/quick_editor.rs) | 86 | Editor rápido de texto/código integrado (`F4`) |

---

## Compilación y Despliegue (Toolchain GNU sin MSVC)

El repositorio incluye el fork parcheado de `rf-gpui` en `vendor/rf-gpui/` (enlazado vía `[patch.crates-io]` en `Cargo.toml`) para compilar nativamente con `stable-x86_64-pc-windows-gnu` sin instalar MSVC ni Visual Studio Build Tools:

```powershell
# 1. Ejecutar pruebas unitarias de los subsistemas clave
cargo test --profile fast -p rf-core -- audio_dsp closed_tabs radial format
cargo test --profile fast -p rf-win -- audio_mirror dock::banner_snap dock::win_start_import dock::startpins dock::ownpins

# 2. Compilar el binario principal optimizado
cargo build --profile fast -p rf-app --bin rustyfiles

# 3. Desplegar atómicamente en %LOCALAPPDATA%\rustyfiles\bin\
.\deploy_bin.ps1
```

> **Compatibilidad de rutas:** El ejecutable conserva el nombre interno `rustyfiles.exe` y la carpeta de configuración `%APPDATA%\rustyfiles\` para preservar sin fricción tus accesos directos, asociaciones de archivos y configuraciones existentes, mientras muestra **JDK-Files (basado en RustyFiles)** en metadatos PE, *Acerca de* y documentación.

---

## Documentación Relacionada

- [CHANGELOG_JDK_FILES.md](CHANGELOG_JDK_FILES.md) — Registro completo de versiones, funcionalidades, correcciones y verificaciones.
- [PRIVACY.md](PRIVACY.md) — Política de privacidad, datos locales y matriz de conexiones.

---

## Licencia y Créditos

Distribuido bajo licencia **MIT** ([LICENSE](LICENSE)).  
Basado en el proyecto original **[RustyFiles](https://github.com/gelenmedya/rustyfiles)** de *Gelen Medya*.  
Desarrollo, endurecimiento de privacidad, optimizaciones de silicio y extensiones **JDK-Files** por **Juvenal Hernández Córdova (`JuveDK` / `JDK`)**.
