# JDK-Files

**Gestor de archivos, Dock y Menú Inicio de alto rendimiento para Windows 11 escrito en Rust (GPUI).**

> **Origen y atribución:** **JDK-Files** es un fork personalizado y optimizado basado en **[RustyFiles](https://github.com/gelenmedya/rustyfiles)** (`v1.3.1-beta.1`, licencia MIT) por *Gelen Medya*. Mantiene toda la velocidad de su motor nativo en Rust e incorpora privacidad estricta sin telemetría, motor autónomo de papelera en silicio, HUD contextual radial totalmente configurable, notificaciones simultáneas perimetrales e importación completa de accesos y grupos del Menú Inicio de Windows 11.

---

## Privacidad y Política de Red

- **Cero telemetría y cero conexiones en segundo plano:** Se eliminaron por completo del código fuente las llamadas HTTP/WinHTTP de auto-actualización (Velopack / GitHub Releases / Store), clima (Open-Meteo), feeds remotos de calendario (`webcal://`), tienda remota de temas, reportes de benchmarks (`/api/r`), avisos externos y búsquedas web directas.
- **Única excepción controlada — Complementos (*Add-ons*):** La sección de **Complementos** (`crates/rf-app/src/addons.rs` y `addons_page.rs`) conserva su acceso a internet bajo demanda para consultar el manifiesto, descargar complementos verificados por SHA-256 y abrir su repositorio fuente cuando el usuario hace clic.

---

## Mejoras Principales sobre RustyFiles

1. **Menú Inicio nativo con grupos de Windows 11 (`start2.bin`):**
   - Decodificador nativo *read-only* de `start2.bin` en Rust + Win32 CNG (`AES-256-CBC`) sin dependencias externas (`crates/rf-win/src/dock/win_start_import.rs`).
   - Importa todos los accesos fijados y todos los grupos/carpetas de Windows 11 sin tope de 24 elementos, conservando accesos propios.
   - Control de densidad (`Automático según Windows Start_Layout`, `Más anclajes`, `Equilibrado`, `Más recomendaciones`, `Máximo de anclajes`), columnas configurables (`6`–`10`) y botón de re-sincronización manual en **Configuración → Dock**.
2. **Notificaciones flotantes simultáneas e imantadas:**
   - Múltiples notificaciones visibles al instante (sin esperar a que expire la anterior), con tamaño variable dinámico y sonido garantizado vía `PlaySoundW` incluso con asistente de concentración activo.
   - Apilado inmediato hacia abajo en bordes laterales y distribución perimetral en bordes superior/inferior (`crates/rf-win/src/dock/banner_snap.rs`, `crates/rf-app/src/dock/notif_banner.rs`).
   - `Alt + clic izquierdo` para arrastrar e imantar a cualquier borde de la pantalla + limpieza de grupos completos.
3. **Menú contextual HUD Radial personalizable + Menú clásico unificado:**
   - HUD radial configurable desde **Configuración → Menú contextual** (`crates/rf-app/src/radial_settings_ui.rs`, `radial_menu.rs`, `crates/rf-core/src/radial.rs`): modo abanico automático en esquinas/bordes, 4 fondos, 4 animaciones bidireccionales (`ring_lock`, `zoom`, `cascade`, `off`), velocidad, escala, tamaño/cantidad de iconos (hasta 36), paletas y estilos de iconos (colores del proyecto, Segoe Fluent, iconos 3D de Windows Shell).
   - Menú rectangular clásico unificado (sin submenú "Mostrar más opciones"), altura fija desplazable con rueda del ratón e indicadores `▲`/`▼`.
4. **Motor autónomo de Papelera en Silicio (`bin_silicon.rs`):**
   - Kernels AVX2 (`core::arch::asm!`), enumeración NT por lotes (`NtQueryDirectoryFile`), borrado POSIX directo y operación autónoma sin `explorer.exe`.
5. **Fluidez, UI y utilidades:**
   - Animación rápida de vidrio quebrado (`240 ms`) exclusiva para cierre de ventanas (no menús).
   - Recorte inteligente con `…` en el centro medido con fuentes reales de GPUI (`middle_ellipsis_measured`), alineación vertical 1:1 del panel lateral contraído ↔ expandido, revelación suave del Dock con `BeginDeferWindowPos`, cálculo automático/configurable de tamaños de carpetas y traducción completa al español.

---

## Compilación (Windows 11 — Toolchain Rust GNU)

Este repositorio incluye el fork parcheado de `rf-gpui` en `vendor/rf-gpui/` (vía `[patch.crates-io]` en `Cargo.toml`) para compilar directamente con `stable-x86_64-pc-windows-gnu` sin requerir MSVC:

```powershell
cargo test --profile fast -p rf-win -- dock::banner_snap dock::win_start_import dock::startpins dock::startpage
cargo build --profile fast -p rf-app --bin rustyfiles
```

---

## Licencia y Créditos

Distribuido bajo licencia **MIT** ([LICENSE](LICENSE)).  
Basado en el trabajo original de **[RustyFiles](https://github.com/gelenmedya/rustyfiles)** por Gelen Medya.  
Adaptación, hardening de red y extensiones **JDK-Files** por **Juvenal Hernández Córdova (`JuveDK` / `JDK`)**.
