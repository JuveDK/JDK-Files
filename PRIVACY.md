# Política de Privacidad — JDK-Files

**JDK-Files** (basado en *RustyFiles*) está diseñado bajo una política estricta de **cero telemetría y control granular de accesos a internet**. No recopila, almacena ni envía datos de uso, analíticas, reportes de fallos ni cuentas de usuario.

Todas las funciones funcionales que pueden usar red se controlan individualmente desde **Configuración → Acerca de → Privacidad y accesos a internet** (aplicándose en caliente sin reiniciar, mediante compuertas atómicas en `crates/rf-win/src/net_policy.rs` y sincronización automática con el proceso del Dock).

---

## Matriz Real de Conexiones de Red y Switches

| Subsistema | Estado por defecto | Switch en Configuración (`settings.toml`) | Comportamiento en JDK-Files |
|---|---|---|---|
| **Complementos (*Add-ons*)** | **ON (`true`)** | `net_allow_addons` | Bajo demanda al abrir **Configuración → Complementos**: consulta el manifiesto, descarga paquetes verificados por SHA-256 (`addons.rs`) y abre el código fuente del complemento solo al hacer clic (`shell::open_addon_url`). Si se apaga, bloquea por completo el tráfico de complementos. |
| **Clima en el Dock (Open-Meteo)** | **OFF (`false`)** | `net_allow_weather` | Sin tráfico alguno mientras está desactivado. Al activarlo, restaura la tarjeta de ciudad/ubicación (`weather_card.rs`) y consulta Open-Meteo por WinHTTP HTTPS (`weather.rs`). |
| **Calendarios remotos (`webcal://` / `.ics`)** | **OFF (`false`)** | `net_allow_calendars` | Lee únicamente la caché `.ics` local mientras está apagado. Al activarlo, sincroniza las URLs configuradas en el reloj del Dock (`cal_feed.rs`, `weather::http_get_calendar`). |
| **Tienda remota de temas (`themes.json`)** | **OFF (`false`)** | `net_allow_themes_market` | Oculta y bloquea descargas remotas por defecto. Al activarlo (desde *Acerca de* o con 1 clic en *Complementos*), habilita la galería e instalación de temas comunitarios (`themes_market.rs`, `addons_page.rs`). |
| **Ferry (LAN mDNS / QUIC)** | **OFF (`false`)** | `net_allow_ferry` | Bloquea mDNS y escucha QUIC de red mientras está desactivado (`rf-nearby/src/lib.rs`, `ferry.rs`). Al activarlo, habilita descubrimiento y transferencia cifrada en red local. |
| **Enlaces externos y búsqueda web** | **OFF (`false`)** | `net_allow_external_links` | Bloquea aperturas externas (`http/https/mailto/webcal`) y búsqueda web desde `quick_search.rs`, `rtl_markdown.rs` y `shell.rs`. Al activarlo, restaura los enlaces y la fila de búsqueda web. |
| **Compartir archivo por LAN + QR** | **Solo LAN local** | *(No requiere internet)* | Levanta un servidor HTTP efímero únicamente en la red local (`crates/rf-win/src/lan_share.rs`) mientras el diálogo está abierto. Nunca contacta servidores externos. |
| **Auto-actualizaciones (GitHub / Velopack / Store)** | **Eliminado permanentemente** | *(Sin switch)* | Removidas permanentemente (`installer.rs`, `package.rs`, `settings_view.rs`) para evitar que releases oficiales de RustyFiles sobrescriban esta edición personalizada. |
| **Telemetría / Benchmarks `/api/r` / Donaciones** | **Eliminado permanentemente** | *(Sin switch)* | Neutralizados de forma permanente en `bench_view.rs`, `installer.rs` y `vendor/rf-gpui`. |

> Las carpetas de red compartidas (SMB), servidores FTP/SFTP o dispositivos locales que el usuario abra manualmente se conectan únicamente por acción directa del usuario con las credenciales proporcionadas al sistema.

---

## Datos Locales

Toda la configuración e índices de **JDK-Files** permanecen localmente en tu equipo:
- Configuración y pines del Dock / Menú Inicio: `%APPDATA%\rustyfiles\` (`settings.toml`, `start-pins.json`, `dock-pins.json`, `directlook.toml`).
- Complementos instalados, historial de pestañas cerradas por grupos (`closed_tabs.json`), historial de carpetas e inventario de unidades offline: `%LOCALAPPDATA%\rustyfiles\`.
- Lectura de `start2.bin` de Windows 11: **estrictamente de solo lectura** (nunca escribe ni altera archivos del sistema de Windows).

---

## Contacto y Código Fuente

Repositorio oficial del fork: https://github.com/JuveDK/JDK-Files  
Proyecto base original (licencia MIT): https://github.com/gelenmedya/rustyfiles
