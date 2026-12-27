# Política de Privacidad — JDK-Files

**JDK-Files** (basado en *RustyFiles*) está diseñado bajo una política estricta de **cero telemetría y cero tráfico en segundo plano**. No recopila, almacena ni envía datos de uso, analíticas, reportes de fallos ni cuentas de usuario.

---

## Matriz Real de Conexiones de Red

| Subsistema | Conexión a Internet | Comportamiento en JDK-Files |
|---|---|---|
| **Complementos (*Add-ons*)** | **Sí — solo bajo demanda explícita** | Al abrir **Configuración → Complementos** o instalar un complemento, descarga el manifiesto y el paquete ZIP verificado mediante SHA-256 (`crates/rf-app/src/addons.rs`), y abre el repositorio fuente en el navegador solo si el usuario hace clic. |
| **Compartir archivo por LAN + QR** | **No (solo LAN local)** | Levanta un servidor HTTP efímero únicamente en la red local (`crates/rf-win/src/lan_share.rs`) mientras el usuario mantiene el diálogo abierto. Nunca contacta servidores externos. |
| **Auto-actualizaciones (GitHub / Velopack / Store)** | **No — eliminado** | Todas las comprobaciones automáticas y descargas remotas de actualizaciones fueron removidas del código (`installer.rs`, `package.rs`). |
| **Clima (Open-Meteo)** | **No — eliminado** | Cliente WinHTTP y consultas a Open-Meteo removidos (`weather.rs`, `weather_card.rs`). |
| **Calendarios remotos (`webcal://`)** | **No — eliminado** | Hilo de descarga periódica eliminado (`cal_feed.rs`). |
| **Tienda remota de temas** | **No — deshabilitado** | Descarga remota de `themes.json` deshabilitada (`themes_market.rs`). |
| **Ferry / mDNS / Búsqueda web / Benchmarks `/api/r` / Enlaces externos** | **No — eliminado / bloqueado** | Deshabilitados permanentemente en `rf-nearby`, `quick_search.rs`, `bench_view.rs`, `shell.rs` y `vendor/rf-gpui`. |

> Las carpetas de red compartidas (SMB), servidores FTP/SFTP o dispositivos locales que el usuario abra manualmente se conectan únicamente por acción directa del usuario con las credenciales proporcionadas al sistema.

---

## Datos Locales

Toda la configuración e índices de **JDK-Files** permanecen localmente en tu equipo:
- Configuración y pines del Dock / Menú Inicio: `%APPDATA%\rustyfiles\` (`settings.toml`, `start-pins.json`, `dock-pins.json`).
- Complementos instalados e inventario de unidades offline: `%LOCALAPPDATA%\rustyfiles\`.
- Lectura de `start2.bin` de Windows 11: **estrictamente de solo lectura** (nunca escribe ni altera archivos del sistema de Windows).

---

## Contacto y Código Fuente

Repositorio oficial del fork: https://github.com/JuveDK/JDK-Files  
Proyecto base original (licencia MIT): https://github.com/gelenmedya/rustyfiles
