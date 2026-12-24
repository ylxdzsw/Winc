//! 会话底部的输入区。文稿按文档保存，输入、选区和撤销沿用普通多行输入框。

use cpui_render::Rect;
use winc_editor::DocumentId;
use winit::event::KeyEvent;
use winit::keyboard::{Key, NamedKey};

use super::Phase;
use crate::app::hits::MuButton;
use crate::app::{App, Focus};
use crate::layout::hit;

impl App {
    /// 恢复窗口时先有标签，等工作区的 Mu 检测完成才有会话和输入框。
    pub(crate) fn mu_prompt_doc(&self) -> Option<DocumentId> {
        if !self.mu_available() {
            return None;
        }
        let doc = self.editor.active().filter(|d| d.mu.is_some())?.id;
        self.mu_draft(doc).map(|_| doc)
    }

    /// 显示可直接输入的命令，`default` 表示沿用 Mu 的设置。
    pub(crate) fn mu_prompt_options(&self, doc: DocumentId) -> String {
        let session = &self.mu.docs[&doc];
        let model = if session.model.is_empty() {
            "default"
        } else {
            &session.model
        };
        let trap = if session.trap.is_empty() {
            "default"
        } else {
            &session.trap
        };
        format!("/model {model}    /trap {trap}")
    }

    /// 每个窗格单独划出输入区，让阅读视图的排版、滚动和命中都使用剩下的高度。
    pub(in crate::app) fn place_mu_prompt(&mut self) {
        let shown = self.mu_prompt_doc().is_some();
        let l = &mut self.layout;
        l.mu_prompt = Rect::default();
        if !shown {
            return;
        }
        let h = crate::view::mu::prompt_height(l.editor.h);
        l.editor.h -= h;
        l.gutter.h = l.editor.h;
        l.text.h = l.editor.h;
        l.mu_prompt = Rect::new(l.editor.x, l.editor.bottom(), l.editor.w, h);
    }

    pub(crate) fn focus_mu_prompt(&mut self) {
        if self.mu_prompt_doc().is_none() {
            return;
        }
        if self.focus != Focus::MuPrompt {
            self.ime.field_preedit.clear();
            self.focus = Focus::MuPrompt;
            self.preview.markdown.focused = false;
            self.preview.markdown.selection = None;
        }
        self.reset_blink();
        self.request_redraw();
    }

    pub(crate) fn can_send_mu(&self, doc: DocumentId) -> bool {
        !matches!(self.mu_state(doc), Phase::Loading | Phase::Running)
            && self.mu_draft(doc).is_some_and(|f| {
                f.text()
                    .lines()
                    .skip_while(|line| line.starts_with("/attach "))
                    .any(|line| !line.trim().is_empty())
            })
            && (self.focus != Focus::MuPrompt || self.ime.field_preedit.is_empty())
    }

    pub(in crate::app) fn click_mu_prompt(&mut self, x: f32, y: f32) {
        self.focus_mu_prompt();
        let Some((doc, button)) = hit(&self.hits.mu_buttons, x, y) else {
            return self.click_field(x, y);
        };
        // 后台事件可能在绘制后改变会话状态，不能把上帧的按钮当作新的操作。
        if self.mu_prompt_doc() != Some(doc) {
            return;
        }
        match (button, self.mu_state(doc)) {
            (MuButton::Send, _) if self.can_send_mu(doc) => self.submit_mu(),
            (MuButton::Stop, Phase::Running) => self.stop_mu(),
            (MuButton::Retry, Phase::Interrupted | Phase::Failed) => self.retry_mu(false),
            (MuButton::Approve, Phase::Trapped) => self.retry_mu(true),
            _ => {}
        }
    }

    pub(in crate::app) fn on_key_mu_prompt(&mut self, event: &KeyEvent, base: &str, cmd: bool) {
        match event.logical_key {
            Key::Named(NamedKey::Enter) if !self.ime.field_preedit.is_empty() => {}
            Key::Named(NamedKey::Enter) if self.pointer.modifiers.shift_key() => {
                self.edit_field(|f| f.insert("\n"));
            }
            Key::Named(NamedKey::Enter) => {
                if !event.repeat
                    && self
                        .mu_prompt_doc()
                        .is_some_and(|doc| self.can_send_mu(doc))
                {
                    self.submit_mu();
                }
            }
            Key::Named(NamedKey::Escape | NamedKey::Tab) => {
                self.ime.field_preedit.clear();
                self.focus = Focus::Editor;
            }
            _ => self.on_key_field(event, base, cmd),
        }
    }
}
