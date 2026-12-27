# JDK-Files

**Gestor de archivos, Dock, Menú Inicio y suite de escritorio de alto rendimiento para Windows 11 — escrito en Rust + GPUI.**

> **Origen y atribución:** **JDK-Files** es un fork personalizado, endurecido y optimizado basado en **[RustyFiles](https://github.com/gelenmedya/rustyfiles)** (`v1.3.1-beta.1`, commit `66d8849`, licencia MIT) creado por *Gelen Medya*. Conserva la base ultrarrápida de RustyFiles y añade endurecimiento estricto de red sin telemetría, motor autónomo de papelera en silicio (AVX2 + NT API), importador nativo de grupos del Menú Inicio de Windows 11 (`start2.bin`), notificaciones simultáneas perimetrales, HUD contextual radial totalmente configurable y utilidades 100 % offline.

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

Auditado estática y dinámicamente con `app-network-auditor` (**0 telemetrías detectadas**). Todas las funciones funcionales con red se controlan con **6 interruptores individuales** en **Configuración → Acerca de → Privacidad y accesos a internet** (implementados con compuertas atómicas lock-free en `crates/rf-win/src/net_policy.rs` y sincronizados al instante con el Dock). Consulta [PRIVACY.md](PRIVACY.md) y [AUDITORIA_OFFLINE_NEUTRO.md](AUDITORIA_OFFLINE_NEUTRO.md) para el detalle completo.

| Subsistemas / Conexiones | Por defecto | Control en Configuración | Detalle |
|---|---|---|---|
| **Complementos (*Add-ons*)** | **ON** | `net_allow_addons` | Bajo demanda (`addons.rs`, `addons_page.rs`, `shell::open_addon_url`): consulta catálogo oficial, verifica paquetes por SHA-256 y abre su repositorio fuente al hacer clic. |
| **Clima en el Dock (Open-Meteo)** | **OFF** | `net_allow_weather` | Restaurado detrás de interruptor (`weather.rs`, `dock/weather_card.rs`): 0 tráfico cuando está apagado; consulta Open-Meteo al activarlo. |
| **Calendarios remotos (`webcal://` / `.ics`)** | **OFF** | `net_allow_calendars` | Solo caché local cuando está apagado; descarga periódica bajo demanda al activarlo (`dock/cal_feed.rs`, `weather::http_get_calendar`). |
| **Tienda remota de temas (`themes.json`)** | **OFF** | `net_allow_themes_market` | Desactivada por defecto; interruptor 1-clic en *Acerca de* y en *Complementos* (`themes_market.rs`, `addons_page.rs`). |
| **Ferry (LAN mDNS / QUIC)** | **OFF** | `net_allow_ferry` | Bloqueado por defecto (`rf-nearby/src/lib.rs`, `ferry.rs`); interruptor 1-clic para activar transferencia cifrada en red local. |
| **Enlaces externos y búsqueda web** | **OFF** | `net_allow_external_links` | Bloquea aperturas externas y búsqueda web (`shell.rs`, `quick_search.rs`, `rtl_markdown.rs`) hasta que el usuario lo active. |
| **Compartir por LAN + QR** | **Solo LAN** | *(Offline)* | Servidor HTTP efímero en interfaz local (`crates/rf-win/src/lan_share.rs`) con QR puro en Rust; nunca sale a internet. |
| **Auto-actualizaciones (Velopack / GitHub / Store) y telemetría** | **Eliminado** | *(Permanente)* | Removidas permanentemente (`installer.rs`, `package.rs`, `bench_view.rs`, `vendor/rf-gpui`) para proteger esta compilación personalizada. |

---

## Novedades y Optimizaciones de JDK-Files

### 1. Menú Inicio Nativo con Grupos de Windows 11 (`start2.bin`)
- **Decodificador nativo read-only (`crates/rf-win/src/dock/win_start_import.rs`)**: descifra `%LOCALAPPDATA%\Packages\Microsoft.Windows.StartMenuExperienceHost_cw5n1h2txyewy\LocalState\start2.bin` usando Rust puro (MT19937) + Win32 CNG (`AES-256-CBC`), sin dependencias criptográficas externas y sin modificar jamás el archivo de Windows.
- **Importación sin tope de 24 elementos**: rescata el 100 % de tus apps fijadas y **todos tus grupos/carpetas** (respetando nombres personalizados y asignando identificadores únicos a carpetas sin título para evitar colisiones), conservando tus accesos extra propios.
- **Densidad y columnas configurables** (**Configuración → Dock → Isla izquierda**):
  - **Densidad de accesos**: `Automático (según Windows Start_Layout)`, `Más anclajes (4+ filas)`, `Equilibrado (3 filas)`, `Más recomendaciones (2 filas)` y `Máximo de anclajes (hasta 8 filas)`.
  - **Columnas de iconos**: `Automático (según tamaño)` o fijo entre `6` y `10` columnas.
  - **Sincronización manual**: botón **Importar desde Windows** con recarga automática entre procesos vía `mtime` de `start-pins.json`.
  - **Escala proporcional de los 6 niveles de tamaño** (`70 %`–`145 %`) en `startpage.rs`.

### 2. Notificaciones Flotantes Simultáneas, Perimetrales y con Sonido Garantizado
- **Sin esperas entre notificaciones (`notif_banner.rs`, `banner_snap.rs`)**: piscina reutilizable de hasta **5 banners simultáneos** (limitados al 24 % del área útil de pantalla para no estorbar) con temporizador independiente y reposicionamiento atómico.
  - **Bordes izquierdo / derecho**: apilado inmediato hacia abajo (o hacia arriba si se ancla en esquina inferior).
  - **Bordes superior / inferior**: distribución horizontal inicial con envoltura perimetral por los costados sin invadir el centro.
- **Tamaño dinámico real**: calcula ancho (`368`–`460 px`) y alto (`108`–`480 px`) según título en mayúsculas, emojis, cuerpo multilínea y acciones XML (`xml_actions.rs`), evitando recortes.
- **Imantación libre y gestión por grupos**: `Alt + clic izquierdo` para arrastrar e imantar a cualquier borde de la pantalla; botón para limpiar grupos completos por app; historial de notificaciones con el doble de altura (`380`–`1200 px`).
- **Sonido garantizado**: reproduce el WAV configurado en el registro de Windows vía `PlaySoundW` incluso cuando el asistente de concentración (`PriorityOnly`) silencia los banners nativos de Windows.

### 3. Menú Contextual HUD Radial Configurable + Menú Clásico Unificado
- **HUD Radial (`radial.rs`, `radial_menu.rs`, `radial_settings_ui.rs`, `radial_trigger.rs`)**:
  - Hasta **36 acciones** distribuidas en anillos concéntricos con **modo abanico automático** cuando el puntero está cerca de bordes o esquinas.
  - Control total desde **Configuración → Menú contextual**: 4 estilos de fondo (`semitransparent`, `scifi`, `none`, `solid`), 4 animaciones bidireccionales apertura/cierre inverso (`ring_lock`, `zoom`, `cascade`, `off`), velocidad (`100`–`500 ms`), escala (`65`–`140 %`), tamaño de iconos (`14`–`32 px`), opacidades, paletas, **5 estilos de iconos** (colores del proyecto, Segoe Fluent, iconos 3D de Windows Shell `shell32`/`imageres`, pack de iconos y tema), chips de visibilidad por acción y botón **Probar HUD**.
- **Menú rectangular clásico unificado (`ctx_menu.rs`, `fluent_menu.rs`)**:
  - Eliminado el submenú *"Mostrar más opciones"*: todas las acciones aparecen directamente en un solo menú de altura fija (`440 px`) desplazable con rueda del ratón e indicadores interactivos `▲` / `▼`.

### 4. Motor Autónomo de Papelera en Silicio (`bin_silicon.rs`)
- Opera reciclado, listado, restauración y vaciado en volúmenes NTFS fijos **sin depender de `explorer.exe`**.
- **Kernels ASM x86-64 AVX2 (`core::arch::asm!`)** auditados con `asmlint` (`0` errores): `sum_u64_fast` (`vpaddq`) y `is_ascii_utf16_fast`.
- **Native NT API (`ntdll.dll`)**: enumeración por lotes en búfer de `64 KB` (`NtQueryDirectoryFile`) y borrado POSIX directo (`NtSetInformationFile`), con creación automática de `$Recycle.Bin\<SID>` + ACLs NTFS + evicción FIFO.
- **Resultados A/B medidos (`N = 1,000` archivos)**: listado **2.03× más rápido** (`55.16 ms` → `27.19 ms`) y reciclado **1.25× más rápido** (`618.25 ms` → `495.04 ms`).

### 5. Herramientas 100 % Offline Integradas
- **Removedor de fondo de imágenes offline (`crates/rf-win/src/bg_remove.rs`)**: genera `*_nobg.png` mediante estimación mediana perimetral + flood-fill perceptual + suavizado alfa de bordes, sin internet ni binarios externos.
- **Compartir archivo por LAN + Código QR (`crates/rf-win/src/lan_share.rs`, `lan_share_ui.rs`)**: servidor HTTP efímero local + codificador QR ISO/IEC 18004 (versiones 1–6) escrito en Rust puro.
- **Inventario de discos offline (`crates/rf-win/src/offline_drives.rs`)**: instantáneas compactas en `%LOCALAPPDATA%\rustyfiles\offline_drives.json` para buscar archivos en discos USB/externos desconectados.
- **Editor rápido integrado con `F4` (`crates/rf-app/src/quick_editor.rs`)**: edición UTF-8 segura hasta `512 KiB` con guardado atómico para código, scripts y configuración.

### 6. Fluidez, Interfaz y Optimizaciones del Sistema
- **Animación de vidrio quebrado (`shatter.rs`, `shatter_mesh.rs`)**: efecto rápido de fisuras/fragmentos (`240 ms`) exclusivo al cerrar ventanas (excluido de menús y HUD radial), con muestreo de color real del fondo y descarte temprano.
- **Dock ultrasuave**: revelación/ocultado cúbico (`280 ms` / `220 ms`) con posicionamiento atómico de las 3 islas mediante `BeginDeferWindowPos` / `EndDeferWindowPos` (`island::place_batch`) para eliminar saltos visuales.
- **Panel lateral con alineación vertical 1:1**: cero desplazamiento al pasar del modo contraído (rail) al expandido, con botón rápido de fijado/expansión junto a *Inicio* y rescate de accesos anclados del Explorador.
- **Recorte inteligente en el centro (`…`)**: medición exacta por ancho real de la columna *Nombre* usando `layout_line` de GPUI (`middle_ellipsis_measured` en `format.rs` / `folder_view.rs`).
- **Cálculo automático configurable de tamaños de carpeta (`foldersize.rs`)**: modos *Manual*, *Automático con tope de 1 s* (`Limit1s`), *Bajo impacto* (1 hilo `THREAD_PRIORITY_LOWEST`) y *Velocidad completa*.
- **Personalización visual y español nativo**: estilo de transparencia inspirado en Arke, selector de fuentes previsualizadas en su propia tipografía, botones para `.bat`/ejecutables, pestaña nueva para Configuración y traducción completa al español.
- **Rendimiento sostenido sin ahorro profundo**: conserva temporizador de alta resolución (`1 ms`) sin forzar estados de ahorro profundo de CPU/GPU; incluye script opcional [aplicar_optimizacion_sistema.ps1](aplicar_optimizacion_sistema.ps1).

---

## Mapa de Módulos Personalizados

| Archivo | Líneas | Responsabilidad |
|---|---:|---|
| [crates/rf-app/src/radial_menu.rs](crates/rf-app/src/radial_menu.rs) | 1,640 | Renderizado GPUI del HUD contextual radial + animaciones bidireccionales |
| [crates/rf-win/src/bin_silicon.rs](crates/rf-win/src/bin_silicon.rs) | 1,515 | Motor autónomo de Papelera en silicio (AVX2 ASM + NT API + SDDL + FIFO) |
| [crates/rf-win/src/dock/shatter.rs](crates/rf-win/src/dock/shatter.rs) | 1,288 | Overlay DX/GDI de desintegración/fisura rápida al cerrar ventanas (`240 ms`) |
| [crates/rf-app/src/dock/notif_banner.rs](crates/rf-app/src/dock/notif_banner.rs) | 1,175 | Piscina multi-banner simultánea, tamaño variable, arrastre Alt+clic y sonido WAV |
| [crates/rf-app/src/radial_settings_ui.rs](crates/rf-app/src/radial_settings_ui.rs) | 590 | Panel completo de personalización del HUD radial en Configuración |
| [crates/rf-core/src/radial.rs](crates/rf-core/src/radial.rs) | 438 | Geometría radial pura y modo abanico automático en bordes/esquinas |
| [crates/rf-win/src/dock/banner_snap.rs](crates/rf-win/src/dock/banner_snap.rs) | 414 | Motor de apilado lateral/perimetral sin solapamiento + imantación a bordes |
| [crates/rf-win/src/lan_share.rs](crates/rf-win/src/lan_share.rs) | 403 | Servidor HTTP efímero solo LAN + generador QR ISO/IEC 18004 en Rust puro |
| [crates/rf-win/src/dock/win_start_import.rs](crates/rf-win/src/dock/win_start_import.rs) | 396 | Decodificador nativo read-only de `start2.bin` (CNG AES-256-CBC) + `Start_Layout` |
| [crates/rf-win/src/toasts/banner.rs](crates/rf-win/src/toasts/banner.rs) | 356 | Helpers Win32 de captura, agrupación de toasts y reproducción WAV |
| [crates/rf-win/src/dock/shatter_mesh.rs](crates/rf-win/src/dock/shatter_mesh.rs) | 318 | Generación de malla de grietas/fragmentos de vidrio |
| [crates/rf-win/src/dock/radial_trigger.rs](crates/rf-win/src/dock/radial_trigger.rs) | 264 | Disparador global configurable para el HUD radial |
| [crates/rf-win/src/toasts/xml_actions.rs](crates/rf-win/src/toasts/xml_actions.rs) | 189 | Extractor de acciones/protocolos desde XML de notificaciones de Windows |
| [crates/rf-win/src/bg_remove.rs](crates/rf-win/src/bg_remove.rs) | 180 | Removedor local offline de fondos de imagen (`*_nobg.png`) |
| [crates/rf-win/src/offline_drives.rs](crates/rf-win/src/offline_drives.rs) | 176 | Inventario buscable de unidades externas/USB desconectadas |
| [crates/rf-app/src/lan_share_ui.rs](crates/rf-app/src/lan_share_ui.rs) | 159 | Diálogo GPUI con vista QR para compartir archivos en LAN |
| [crates/rf-app/src/quick_editor.rs](crates/rf-app/src/quick_editor.rs) | 80 | Editor rápido de texto/código integrado (`F4`) |
| [crates/rf-win/src/net_policy.rs](crates/rf-win/src/net_policy.rs) | 67 | Compuertas atómicas lock-free para los 6 switches de privacidad y acceso a red |

---

## Compilación y Despliegue (Toolchain GNU sin MSVC)

El repositorio incluye el fork parcheado de `rf-gpui` en `vendor/rf-gpui/` (enlazado vía `[patch.crates-io]` en `Cargo.toml`) para compilar nativamente con `stable-x86_64-pc-windows-gnu` sin instalar MSVC ni Visual Studio Build Tools:

```powershell
# 1. Ejecutar pruebas unitarias de los subsistemas clave
cargo test --profile fast -p rf-win -- dock::banner_snap dock::win_start_import dock::startpins dock::startpage

# 2. Compilar el binario principal optimizado
cargo build --profile fast -p rf-app --bin rustyfiles

# 3. Desplegar atómicamente en %LOCALAPPDATA%\rustyfiles\bin\
.\deploy_bin.ps1
```

> **Compatibilidad de rutas:** El ejecutable conserva el nombre interno `rustyfiles.exe` y la carpeta de configuración `%APPDATA%\rustyfiles\` para preservar sin fricción tus accesos directos, asociaciones de archivos y configuraciones existentes, mientras muestra **JDK-Files (basado en RustyFiles)** en metadatos PE, *Acerca de* y documentación.

---

## Documentación Relacionada

- [CHANGELOG_JDK_FILES.md](CHANGELOG_JDK_FILES.md) — Registro completo de cambios, correcciones de bugs y verificaciones de esta versión.
- [PRIVACY.md](PRIVACY.md) — Política de privacidad y matriz de conexiones de JDK-Files.
- [AUDITORIA_OFFLINE_NEUTRO.md](AUDITORIA_OFFLINE_NEUTRO.md) — Auditoría técnica de red, hardening offline y benchmarks del motor de papelera en silicio.
- [PROJECT_MEMORY.md](PROJECT_MEMORY.md) — Mapa técnico jerárquico de arquitectura, invariantes y ramas atípicas.

---

## Licencia y Créditos

Distribuido bajo licencia **MIT** ([LICENSE](LICENSE)).  
Basado en el proyecto original **[RustyFiles](https://github.com/gelenmedya/rustyfiles)** de *Gelen Medya*.  
Desarrollo, endurecimiento de privacidad, optimizaciones de silicio y extensiones **JDK-Files** por **Juvenal Hernández Córdova (`JuveDK` / `JDK`)**.
