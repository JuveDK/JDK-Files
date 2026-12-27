//! UI dialogs for:
//! 1. Local LAN File Share + native QR Code (`rf_win::lan_share`, 100% local LAN-only).
//! 2. Offline Drives Inventory search & management (`rf_win::offline_drives`).

use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;

use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::*;
use rf_win::lan_share::{LanShareHandle, QrMatrix};

struct QrCardView {
    qr: QrMatrix,
    url: String,
    file_info: String,
}

impl Render for QrCardView {
    fn render(&mut self, window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        let p = crate::theme::Palette::for_window(window);
        let n = self.qr.size;
        let cell_px = if n <= 25 { 6.0 } else if n <= 33 { 5.0 } else { 4.0 };
        let mut rows = v_flex().p(px(10.)).bg(gpui_kit::white()).rounded(px(8.));
        for y in 0..n {
            let mut row = h_flex();
            for x in 0..n {
                let dark = self.qr.get(x, y);
                row = row.child(
                    div()
                        .size(px(cell_px))
                        .bg(if dark { gpui_kit::black() } else { gpui_kit::white() }),
                );
            }
            rows = rows.child(row);
        }
        v_flex()
            .w_full()
            .items_center()
            .gap_3()
            .py_2()
            .child(rows)
            .child(
                div()
                    .w_full()
                    .px_3()
                    .py_2()
                    .rounded(px(6.))
                    .bg(p.tile_bg)
                    .border_1()
                    .border_color(p.border)
                    .text_xs()
                    .text_color(p.text)
                    .text_center()
                    .child(self.url.clone()),
            )
            .child(div().text_xs().text_color(p.text_secondary).child(self.file_info.clone()))
    }
}

/// Starts a local LAN-only HTTP server for `path` and displays a native QR Code dialog.
pub fn open_lan_share(path: PathBuf, window: &mut Window, cx: &mut App) {
    let handle = match rf_win::lan_share::start_share(&path) {
        Ok(h) => Arc::new(h),
        Err(e) => {
            crate::prompt::notice("Compartir en red local (QR)", format!("No se pudo iniciar el servidor local: {e}"), window, cx);
            return;
        }
    };
    let qr = handle.qr.clone();
    let url = handle.url.clone();
    let url_copy = url.clone();
    let file_info = format!("{} · {} · Solo red local (Wi-Fi/LAN)", handle.file_name, rf_core::format::size(handle.file_size));
    let stop_handle: Arc<LanShareHandle> = handle.clone();

    let body: crate::prompt::MakeBody = Box::new(move |_submit, _w, cx| {
        let view = cx.new(|_| QrCardView { qr, url, file_info });
        crate::prompt::Body {
            view: view.into(),
            has_keys: Rc::new(|_, _| false),
            enter: Rc::new(|_, _, _| {}),
        }
    });

    crate::prompt::show_form(
        "Compartir en red local (QR)",
        Some("Escanea el código desde tu teléfono o PC en la misma red Wi-Fi. Cero internet.".to_string()),
        body,
        vec![
            crate::prompt::Button::new("Copiar enlace", crate::prompt::Kind::Normal, move |_, _, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(url_copy.clone()));
                Err("Enlace copiado al portapapeles. El servidor sigue activo hasta que pulses Detener.".into())
            }),
            crate::prompt::Button::new("Detener y cerrar", crate::prompt::Kind::Primary, move |_, _, _| {
                stop_handle.stop();
                Ok(())
            }),
        ],
        window,
        cx,
    );
}

/// Opens the Offline Drives Inventory search dialog so unplugged USB/external disks can be searched.
pub fn open_offline_search(window: &mut Window, cx: &mut App) {
    let snaps = rf_win::offline_drives::list_snapshots();
    if snaps.is_empty() {
        crate::prompt::notice(
            "Inventario de discos offline",
            "Aún no hay discos guardados.\nHaz clic derecho dentro de cualquier unidad o carpeta externa y elige «Guardar inventario offline».".into(),
            window,
            cx,
        );
        return;
    }
    let summary = snaps
        .iter()
        .map(|s| format!("• {} ({}) — {} archivos ({})", s.label, s.root, s.total_files, rf_core::format::size(s.total_bytes)))
        .collect::<Vec<_>>()
        .join("\n");

    crate::prompt::show(
        "Buscar en discos offline",
        Some(format!("Discos indexados:\n{summary}\n\nEscribe parte del nombre del archivo o carpeta a buscar:")),
        Some((String::new(), "Ej. factura, fotos_2025, .mp4…".to_string())),
        vec![
            crate::prompt::Button::new("Buscar", crate::prompt::Kind::Primary, move |text, window, cx| {
                let q = text.unwrap_or_default().trim().to_string();
                if q.is_empty() {
                    return Err("Escribe un texto para buscar.".into());
                }
                let hits = rf_win::offline_drives::search_offline(&q, 40);
                let msg = if hits.is_empty() {
                    format!("No se encontraron coincidencias para «{q}» en los discos offline.")
                } else {
                    let lines = hits
                        .iter()
                        .map(|h| {
                            let kind = if h.is_dir { "[Carpeta]".to_string() } else { rf_core::format::size(h.size) };
                            format!("[{}] {}\\{}  ({})", h.drive_label, h.drive_root.trim_end_matches('\\'), h.rel_path, kind)
                        })
                        .collect::<Vec<_>>()
                        .join("\n");
                    format!("{} resultado(s) para «{q}»:\n\n{lines}", hits.len())
                };
                let msg_copy = msg.clone();
                crate::prompt::show(
                    format!("Resultados offline — {q}"),
                    Some(msg),
                    None,
                    vec![
                        crate::prompt::Button::new("Copiar resultados", crate::prompt::Kind::Normal, move |_, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(msg_copy.clone()));
                            Ok(())
                        }),
                        crate::prompt::Button::cancel(),
                    ],
                    window,
                    cx,
                );
                Ok(())
            }),
            crate::prompt::Button::cancel(),
        ],
        window,
        cx,
    );
}
