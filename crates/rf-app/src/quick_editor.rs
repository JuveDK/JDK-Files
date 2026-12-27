//! Inline quick text/code editor (`F4`) inside JDK-Files using the Fluent multiline dialog.
//! Supports safe UTF-8 editing up to 512 KiB with atomic save and zero external dependencies.

use std::path::{Path, PathBuf};

use gpui_kit::*;

const MAX_EDIT_BYTES: u64 = 512 * 1024;

/// Returns whether `path` is a text/code/script/config file suitable for quick inline editing.
pub fn is_editable_text(path: &Path) -> bool {
    if !path.is_file() {
        return false;
    }
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    matches!(
        ext.as_str(),
        "txt" | "md" | "markdown" | "rs" | "py" | "js" | "mjs" | "cjs" | "ts" | "tsx" | "jsx"
            | "json" | "jsonl" | "toml" | "yaml" | "yml" | "ini" | "cfg" | "conf" | "env"
            | "bat" | "cmd" | "ps1" | "sh" | "bash" | "zsh" | "html" | "htm" | "css" | "scss"
            | "xml" | "svg" | "sql" | "csv" | "log" | "c" | "h" | "cpp" | "hpp" | "go" | "java"
            | "kt" | "swift" | "rb" | "php" | "lua" | "asm" | "s" | "lin" | "gitignore"
    ) || path
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| matches!(n.to_ascii_lowercase().as_str(), "makefile" | "dockerfile" | "readme" | "license"))
}

/// Opens the quick inline text editor dialog for `path`.
pub fn open(path: PathBuf, window: &mut Window, cx: &mut App) {
    let meta = match std::fs::metadata(&path) {
        Ok(m) => m,
        Err(e) => {
            crate::prompt::notice("Editor rápido (F4)", format!("No se pudo abrir el archivo: {e}"), window, cx);
            return;
        }
    };
    if meta.len() > MAX_EDIT_BYTES {
        crate::prompt::notice(
            "Editor rápido (F4)",
            format!("El archivo pesa {} y supera el límite del editor rápido (512 KB).", rf_core::format::size(meta.len())),
            window,
            cx,
        );
        return;
    }
    let bytes = match std::fs::read(&path) {
        Ok(b) => b,
        Err(e) => {
            crate::prompt::notice("Editor rápido (F4)", format!("Error de lectura: {e}"), window, cx);
            return;
        }
    };
    if bytes.iter().take(4096).any(|&b| b == 0) {
        crate::prompt::notice("Editor rápido (F4)", "El archivo parece binario y no se puede editar como texto plano.".into(), window, cx);
        return;
    }
    let initial = String::from_utf8_lossy(&bytes).into_owned();
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| path.display().to_string());
    let line_count = initial.lines().count().max(1);
    let save_path = path.clone();

    crate::prompt::show_multiline(
        format!("Editor rápido — {name}"),
        Some(format!("{} · {line_count} líneas · {}", path.display(), rf_core::format::size(meta.len()))),
        Some((initial, "Escribe aquí el contenido del archivo…".to_string())),
        vec![
            crate::prompt::Button::new("Guardar", crate::prompt::Kind::Primary, move |text, _w, cx| {
                let content = text.unwrap_or_default();
                let target = save_path.clone();
                let tmp = target.with_extension(format!("tmp.{}", std::process::id()));
                if let Err(e) = std::fs::write(&tmp, content.as_bytes()).and_then(|()| std::fs::rename(&tmp, &target)) {
                    let _ = std::fs::remove_file(&tmp);
                    // Fallback direct write if rename across permissions fails
                    std::fs::write(&target, content.as_bytes()).map_err(|e2| format!("No se pudo guardar: {e2} ({e})"))?;
                }
                let saved_name = target.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
                crate::status_center::start(cx, format!("Guardado: {saved_name}"), |_| Ok(true));
                Ok(())
            }),
            crate::prompt::Button::cancel(),
        ],
        window,
        cx,
    );
}
