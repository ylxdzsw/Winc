//! Mu 会话的多行输入框和操作按钮。

use super::*;
use crate::app::Focus;
use crate::app::hits::MuButton;
use crate::app::mu::Phase;
use crate::app::preview::markdown::laid::MAX_WIDTH;

const GAP: f32 = 8.0;
const FOOTER: f32 = 26.0;

/// 高度只随窗格变化，输入时不挤动会话。超出三行后在框内滚动。
pub(crate) fn prompt_height(height: f32) -> f32 {
    let rows = (height / 160.0).floor().clamp(1.0, 3.0);
    (5.0 * GAP + FOOTER + rows * AREA_LINE).min((height * 0.75).floor().max(0.0))
}

pub(super) fn draw(app: &mut App, frame: &mut Frame<'_>) {
    let area = app.layout.mu_prompt;
    if area.w < 40.0 || area.h < 4.0 * GAP + AREA_LINE {
        return;
    }
    let Some(doc) = app.mu_prompt_doc() else {
        return;
    };
    let focused = app.focus == Focus::MuPrompt;
    let margin = ((area.w - MAX_WIDTH) / 2.0)
        .round()
        .max(if area.w < 240.0 { 4.0 } else { 16.0 });
    let card = area.inset(margin, GAP);
    field_box(app, frame, card, app.palette.editor_bg, focused, false);

    let mut text = card.inset(GAP, GAP);
    if text.h >= AREA_LINE + GAP + FOOTER {
        let row = Rect::new(text.x, text.bottom() - FOOTER, text.w, FOOTER);
        draw_footer(app, frame, doc, row);
        text.h -= FOOTER + GAP;
    }
    let mut field = std::mem::take(app.mu_draft_mut(doc));
    let wrap = wrap_area_field(app, frame, text.w, &mut field, focused);
    let caret = draw_area_field(
        app,
        frame,
        text,
        &mut field,
        wrap,
        t!("mu-input-placeholder"),
        focused,
    );
    *app.mu_draft_mut(doc) = field;
    if let Some(caret) = caret {
        app.ime.cursor = Some(caret);
    }
}

fn draw_footer(app: &mut App, frame: &mut Frame<'_>, doc: winc_editor::DocumentId, row: Rect) {
    let (status, action) = match app.mu_state(doc) {
        Phase::Idle => (t!("mu-input-keys"), None),
        Phase::Loading => (t!("mu-input-loading"), None),
        Phase::Running => (
            t!("mu-input-running"),
            Some((MuButton::Stop, t!("mu-input-stop"))),
        ),
        Phase::Trapped => (
            t!("mu-input-trapped"),
            Some((MuButton::Approve, t!("mu-input-approve"))),
        ),
        Phase::Interrupted => (
            t!("mu-input-interrupted"),
            Some((MuButton::Retry, t!("editor-retry"))),
        ),
        Phase::Failed => (
            t!("mu-input-failed"),
            Some((MuButton::Retry, t!("editor-retry"))),
        ),
    };
    let (x, y) = app.mouse();
    let mut right = row.right();
    let pad = if row.w < 180.0 { 8.0 } else { 24.0 };
    for (button, label) in std::iter::once((MuButton::Send, t!("mu-input-send"))).chain(action) {
        let width = (frame.measure(Font::ui(app.fonts.ui), label).ceil() + pad).min(right - row.x);
        if width <= 0.0 {
            break;
        }
        let rect = Rect::new(right - width, row.y, width, row.h);
        let role = match button {
            MuButton::Send => ButtonRole::Primary,
            MuButton::Stop => ButtonRole::Destructive,
            _ => ButtonRole::Normal,
        };
        let enabled = button != MuButton::Send || app.can_send_mu(doc);
        let hovered = rect.contains(x, y);
        draw_action_button(app, frame, rect, label, role, enabled, hovered);
        if enabled {
            app.hits.mu_buttons.push((rect, (doc, button)));
        }
        right = rect.x - GAP;
    }
    let font = Font::ui(app.fonts.ui_small);
    if frame.measure(font, status) <= right - row.x {
        let end = ui_text_small(frame, app, row.x, row, status, app.palette.text_dim, row);
        let options = app.mu_prompt_options(doc);
        let x = right - GAP - frame.measure(font, &options);
        if x >= end + 2.0 * GAP {
            ui_text_small(frame, app, x, row, &options, app.palette.text_muted, row);
        }
    }
}
