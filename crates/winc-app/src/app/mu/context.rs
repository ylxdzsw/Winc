//! 「询问 Mu」只准备文稿，不自动提交。引用主目录以外的文件时用所在主机的绝对路径。

use std::fmt::Write;
use std::path::{Path, PathBuf};

use winc_core::Lines;
use winc_i18n::t;

use super::{App, Phase};

impl App {
    /// 图片只留在文稿里，删除 /attach 行即可取消发送；提交前不写本机或远端文件。
    pub(in crate::app) fn paste_mu_image(&mut self, png: Vec<u8>) {
        let Some(doc) = self.mu_prompt_doc() else {
            return;
        };
        let c = self.mu.docs.get_mut(&doc).unwrap();
        c.images.push(png);
        let line = format!("/attach clipboard:{}\n", c.images.len());
        self.edit_field(|field| {
            let caret = field.caret();
            field.set_caret(0, false);
            let changed = field.insert(&line);
            field.set_caret(caret + line.len(), false);
            changed
        });
    }

    fn mu_reference(&self, path: &Path) -> String {
        self.editor
            .root()
            .and_then(|root| winc_backend::relative_lossy(path, root))
            .filter(|name| !name.is_empty() && !name.starts_with('-'))
            .map(|name| {
                if cfg!(windows) {
                    name.replace('\\', "/")
                } else {
                    name
                }
            })
            .unwrap_or_else(|| {
                winc_editor::wsl::locate_here(path)
                    .map_or_else(|| winc_backend::native_lossy(path).into_owned(), |p| p.path)
            })
            .replace(['\r', '\n'], " ")
    }

    pub(in crate::app) fn ask_mu_paths(&mut self, paths: &[PathBuf]) {
        let mut files = String::new();
        let mut context = String::new();
        for path in paths {
            let name = self.mu_reference(path);
            let ext = path
                .extension()
                .unwrap_or_default()
                .to_string_lossy()
                .to_ascii_lowercase();
            if matches!(
                ext.as_str(),
                "png" | "jpg" | "jpeg" | "gif" | "webp" | "wav" | "mp3"
            ) {
                let _ = writeln!(files, "/attach {name}");
            } else {
                let _ = writeln!(context, "File: {name}");
            }
        }
        self.add_mu_context(&files, &context);
    }

    pub(in crate::app) fn ask_mu(&mut self) {
        let Some(doc) = self.editor.active() else {
            return self.new_mu();
        };
        if !doc.edits_text() {
            if let Some(path) = doc.path.clone() {
                self.ask_mu_paths(&[path]);
            }
            return;
        }
        let text = doc.text();
        let selected = doc.selection.range();
        let first = text.line_of(selected.start);
        let last = text.line_of(selected.end.saturating_sub(1)).max(first);
        let name = doc
            .path
            .as_deref()
            .map_or_else(|| doc.name().into_owned(), |path| self.mu_reference(path));
        let mut context = format!("File: {name}:{}", first + 1);
        if last > first {
            let _ = write!(context, "-{}", last + 1);
        }
        if doc.is_dirty() || doc.path.is_none() {
            context.push_str(" (unsaved)");
        }
        context.push('\n');
        if !selected.is_empty() || doc.is_dirty() || doc.path.is_none() {
            let range = if selected.is_empty() {
                0..text.end_pos()
            } else {
                selected
            };
            let Some(snippet) = text.text_range(range.start, range.end, 512 << 10) else {
                return self.flash(t!("mu-too-large"));
            };
            super::transcript::code(&mut context, "", &snippet);
        }
        self.add_mu_context("", &context);
    }

    fn add_mu_context(&mut self, files: &str, context: &str) {
        if !self.mu_available() {
            return;
        }
        let session = self
            .editor
            .documents
            .iter()
            .find_map(|doc| {
                let id = doc.mu.as_ref()?;
                (!id.is_empty() && self.mu_state(doc.id) == Phase::Idle).then(|| id.clone())
            })
            .unwrap_or_default();
        self.open_mu(&session);
        let Some(doc) = self.editor.active().filter(|d| d.mu.is_some()) else {
            return;
        };
        let field = self.mu_draft_mut(doc.id);
        let separator =
            if field.text().is_empty() || field.text().ends_with('\n') || context.is_empty() {
                ""
            } else {
                "\n"
            };
        let draft = format!("{files}{}{separator}{context}", field.text());
        field.set_text(&draft);
        field.set_caret(draft.len(), false);
    }
}
