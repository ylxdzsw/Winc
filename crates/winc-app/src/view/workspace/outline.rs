//! 文件视图底部的标题行和展开时的符号树或 Mu 会话列表。
//!
//! 标题行与提交视图的储藏一组相同：小一号的次要色字，箭头随展开的比例旋转。行的样式与文件树
//! 相同：每深一层缩进 `TREE_INDENT` 并画一条参考线，有下级的符号行首是箭头，后面是表示种类的
//! 线条图标和符号名；下级展开、收起的动画也与文件树相同。光标所在（或键盘选中）的符号铺选中的
//! 底色。可点击的位置在绘制时记入 `app.hits.outline`。

use std::borrow::Cow;
use std::f32::consts::FRAC_PI_2;

use winc_editor::symbols::SymbolKind;
use winc_i18n::t;

use super::*;
use crate::app::{
    Focus, OUTLINE_GAP, OUTLINE_TOP, OutlineEmpty, OutlineTarget, outline_has_children,
};
use crate::icons::SymbolGlyph;
use crate::layout::tree_row_slot;
use crate::theme::{BUTTON_SMALL, TREE_INDENT};

/// 第一级箭头的中心离标题行底色左边的距离（逻辑像素），与文件树第一级目录的箭头同一列。
const ARROW: f32 = 10.0;
/// 标题文字离底色左边的距离（逻辑像素）：箭头右边再隔 10，与储藏一组的标题相同。
const TITLE: f32 = ARROW + 10.0;
/// 第一级缩进起点离列表左边的距离（逻辑像素），与文件树相同：箭头在其右 4，图标在其右 14。
const INDENT: f32 = 14.0;
/// 第一级符号名离列表左边的距离（逻辑像素），与文件树的名字同一列。
const LABEL: f32 = 48.0;

/// 绘制文件视图底部的大纲；不在文件视图时不绘制。
pub(in crate::view) fn draw_outline(app: &mut App, frame: &mut Frame<'_>) {
    let section = app.layout.outline;
    if section.h <= 0.0 {
        return;
    }
    let mu = app.mu_list_selected();
    if !mu {
        app.sync_outline(std::time::Instant::now());
        app.reveal_outline_current();
    }
    let p = &*app.palette;
    let clip = app.layout.sidebar.intersect(section);
    // 文件树滚到底时最后几行延伸到大纲下方：先铺侧栏底色遮住它们，再画分隔线。
    frame.surface_clipped(section, 0.0, p.sidebar_bg, clip);
    frame.rect_clipped(
        Rect::new(section.x, section.y, section.w, 1.0),
        0.0,
        p.separator,
        clip,
    );
    let mut hits = Vec::new();

    let header = app.outline_header();
    let band = Rect::new(
        header.x + 8.0,
        header.y + OUTLINE_TOP,
        (header.w - 16.0).max(0.0),
        (header.h - OUTLINE_TOP - OUTLINE_GAP).max(0.0),
    );
    let fold =
        (!mu && app.panels.outline.open && !app.panels.outline.items.is_empty()).then(|| {
            let y = band.y + (band.h - BUTTON_SMALL) / 2.0;
            Rect::new(band.right() - BUTTON_SMALL, y, BUTTON_SMALL, BUTTON_SMALL)
        });
    if let Some(button) = fold {
        draw_fold_all(app, frame, button, clip);
        hits.push((button, OutlineTarget::FoldAll));
    }
    if app.mu_available() {
        draw_tabs(app, frame, band, clip, &mut hits);
    } else {
        if app.pointer.hover == Hover::Outline(OutlineTarget::Header) {
            let shade = Rect::new(band.x, band.y + 1.0, band.w, band.h - 2.0);
            frame.rect_clipped(shade, RADIUS_ROW, p.hover, clip);
        }
        let title = t!("workspace-outline-title");
        ui_text_small(frame, app, band.x + TITLE, band, title, p.text_muted, clip);
        hits.push((band, OutlineTarget::Header));
    }
    let cy = band.y + band.h / 2.0;
    // 箭头随展开的进度从朝右转到朝下。
    let open = f32::from(u8::from(app.panels.outline.open));
    let share = app.panels.outline.motion.map_or(open, |(_, clock)| {
        let progress = clock.progress();
        if app.panels.outline.open {
            progress
        } else {
            1.0 - progress
        }
    });
    let turned = share * FRAC_PI_2;
    icons::chevron_turned(frame, (band.x + ARROW, cy), 6.0, turned, p.text_dim, clip);
    let list = app.outline_list();
    if list.h > 0.0 {
        if mu {
            let scroll = app.outline_scroll().min(app.outline_max_scroll());
            let content = (app.mu_sessions().len() + 1) as f32 * TREE_ROW;
            draw_sessions(app, frame, list, scroll, &mut hits);
            draw_scrollbar(app, frame, ScrollArea::Outline, 0, list, scroll, content);
        } else if let Some(empty) = app.panels.outline.empty {
            let title = match empty {
                OutlineEmpty::NoFile => t!("workspace-outline-no-file"),
                OutlineEmpty::NotText => t!("workspace-outline-unsupported"),
                OutlineEmpty::TooLarge => t!("workspace-outline-too-large"),
                OutlineEmpty::NoSymbols => t!("workspace-outline-no-symbols"),
                OutlineEmpty::Reading => t!("workspace-outline-reading"),
                OutlineEmpty::NoBookmarks => t!("workspace-outline-no-bookmarks"),
                OutlineEmpty::NoContents => t!("workspace-outline-no-contents"),
            };
            // 说明在列表里上下、左右居中：大纲高度可以拖动，居中参照列表本身。
            draw_empty_state(app, frame, (list, list), title, None);
        } else {
            draw_rows(app, frame, list, &mut hits);
        }
    }
    app.hits.outline = hits;
}

/// 标签只占标题所需的宽度；共用的箭头和余下空白控制当前标签的展开与收起。
fn draw_tabs(
    app: &App,
    frame: &mut Frame<'_>,
    band: Rect,
    clip: Rect,
    hits: &mut Vec<(Rect, OutlineTarget)>,
) {
    use OutlineTarget::{Header, MuHeader, MuNew};
    let p = &*app.palette;
    let active = if app.mu_list_selected() {
        MuHeader
    } else {
        Header
    };
    let both = app.config.outline != Some(false);
    let mut x = band.x + TITLE;
    let cy = band.y + band.h / 2.0;
    let sessions = app.mu_sessions();
    let attention = sessions.iter().any(|s| s.attention);
    let running = sessions.iter().any(|s| s.running);
    for (target, title) in [(Header, t!("workspace-outline-title")), (MuHeader, "Mu")] {
        if !both && target == Header {
            continue;
        }
        let activity = target == MuHeader && (attention || running);
        let width = frame.measure(Font::ui(app.fonts.ui_small), title);
        let w = width + 16.0 + if activity { 16.0 } else { 0.0 };
        let tab = Rect::new(x, band.y, w, band.h);
        let hovered = app.pointer.hover == Hover::Outline(target);
        let on = target == active && both;
        let shade = if both { tab } else { band }.inset(0.0, 1.0);
        draw_button(frame, p, shade, clip, hovered, on);
        let color = if hovered || on { p.text } else { p.text_muted };
        let left = if both { x + 8.0 } else { x };
        let end = ui_text_small(frame, app, left, tab, title, color, clip);
        if activity {
            draw_activity(frame, p, (end + 10.0, cy), attention, clip);
        }
        hits.push((tab, target));
        x = tab.right() + 2.0;
    }
    let left = if both { x } else { band.right() - BUTTON_SMALL };
    let add = Rect::new(left, cy - BUTTON_SMALL / 2.0, BUTTON_SMALL, BUTTON_SMALL);
    let hovered = app.pointer.hover == Hover::Outline(MuNew);
    draw_button(frame, p, add, clip, hovered, false);
    let color = if hovered { p.text } else { p.text_muted };
    icons::plus(frame, center(add), 8.0, color, clip);
    hits.push((add, MuNew));
    hits.push((band, active));
}

/// 需要处理的会话优先；标题在收起或切到大纲时也显示这一标记。
fn draw_activity(
    frame: &mut Frame<'_>,
    p: &Palette,
    (x, y): (f32, f32),
    attention: bool,
    clip: Rect,
) {
    if attention {
        icons::warning(frame, (x, y), p.warning, clip);
    } else {
        frame.rect_clipped(Rect::new(x - 3.0, y - 3.0, 6.0, 6.0), 3.0, p.accent, clip);
    }
}

/// Mu 返回 UTC 时间，保留 Z 以区别于本地时间。往年的会话只列日期。
fn activity_time(iso: &str, year: &str) -> String {
    match (iso.get(5..10), iso.get(11..16)) {
        (Some(date), Some(time)) if iso.starts_with(year) => format!("{date} {time}Z"),
        _ => iso.get(..10).unwrap_or_default().to_owned(),
    }
}

/// 会话已经按活动时间排好；与文件树一样只绘制落在视口里的行。
fn draw_sessions(
    app: &App,
    frame: &mut Frame<'_>,
    list: Rect,
    scroll: f32,
    hits: &mut Vec<(Rect, OutlineTarget)>,
) {
    let rows = app.mu_sessions();
    if rows.is_empty() {
        draw_empty_state(app, frame, (list, list), t!("mu-list-empty"), None);
        return;
    }
    let p = &*app.palette;
    let highlight = app.mu_list_highlight();
    let focused = app.focus == Focus::Outline;
    let year = crate::system::local_time().0.to_string();
    let scroll = drawn_scroll(scroll);
    let first = (scroll / TREE_ROW).floor() as usize;
    let shown = (list.h / TREE_ROW).ceil() as usize + 1;
    for (i, session) in rows.iter().enumerate().skip(first).take(shown) {
        let (row, clip) = tree_row_slot(list, scroll, i, None, 0.0);
        if row.y >= clip.bottom() {
            break;
        }
        let target = OutlineTarget::MuRow(i);
        let hovered = app.pointer.hover == Hover::Outline(target);
        let pill = row.inset(8.0, 1.0);
        if let Some(color) = row_color(p, highlight == Some(i), focused, hovered) {
            frame.rect_clipped(pill, RADIUS_ROW, color, clip);
        }
        if session.attention || session.running {
            let center = (pill.x + ARROW, icon_center_y(app, row, app.fonts.ui));
            draw_activity(frame, p, center, session.attention, clip);
        }
        let time = activity_time(&session.updated_at, &year);
        let right = pill.right() - 6.0 - frame.measure(Font::ui(app.fonts.ui_small), &time);
        ui_text_small(frame, app, right, row, &time, p.text_muted, clip);
        let left = pill.x + TITLE;
        let title = ellipsize(
            frame,
            &session.title,
            app.fonts.ui,
            (right - left - 8.0).max(0.0),
        );
        ui_text(frame, app, left, row, &title, p.text, clip);
        hits.push((row.intersect(clip), target));
    }
}

/// 绘制标题行右端的「全部折叠」（有展开着的符号时）或「全部展开」按钮。
fn draw_fold_all(app: &App, frame: &mut Frame<'_>, button: Rect, clip: Rect) {
    let p = &*app.palette;
    let hovered = app.pointer.hover == Hover::Outline(OutlineTarget::FoldAll);
    draw_button(frame, p, button, clip, hovered, false);
    let color = if hovered { p.text } else { p.text_muted };
    if app.outline_any_expanded() {
        icons::collapse_all(frame, center(button), color, clip);
    } else {
        icons::expand_all(frame, center(button), color, clip);
    }
}

/// 绘制列表中露出的各行，并记下每行和行首箭头的位置。
///
/// 每行的几何与文件树相同（缩进、参考线、箭头、图标和名字各列对齐，见 `draw_tree_entry`）；
/// 下级正在展开或收起时按 [`tree_row_slot`] 排布：那一段只露出一部分，下面的行随之移动。
fn draw_rows(
    app: &mut App,
    frame: &mut Frame<'_>,
    list: Rect,
    hits: &mut Vec<(Rect, OutlineTarget)>,
) {
    let p = &*app.palette;
    let layout = app.outline_layout();
    let rows = &layout.rows;
    let content = (rows.len() + 1) as f32 * TREE_ROW - layout.hidden;
    let scroll = app
        .panels
        .outline
        .scroll
        .clamp(0.0, (content - list.h).max(0.0));
    app.panels.outline.scroll = scroll;
    let scroll = drawn_scroll(scroll);
    let highlight = app.outline_highlight(&app.outline_rows());
    let focused = app.focus == Focus::Outline;
    let items = &app.panels.outline.items;
    let pages = matches!(app.panels.outline.kind, crate::app::OutlineKind::Pages(_));
    let first = (scroll / TREE_ROW).floor().max(0.0) as usize;
    let shown =
        (list.h / TREE_ROW).ceil() as usize + 1 + (layout.hidden / TREE_ROW).ceil() as usize;
    for (v, &i) in rows.iter().enumerate().skip(first).take(shown) {
        let (row, clip) = tree_row_slot(list, scroll, v, layout.block, layout.hidden);
        if row.bottom() <= clip.y || row.y >= clip.bottom() {
            continue;
        }
        let symbol = &items[i];
        let hovered = matches!(
            app.pointer.hover,
            Hover::Outline(OutlineTarget::Row(h) | OutlineTarget::Arrow(h)) if h == i
        );
        let pill = Rect::new(
            row.x + 8.0,
            row.y + 1.0,
            (row.w - 16.0).max(0.0),
            row.h - 2.0,
        );
        if let Some(color) = row_color(p, highlight == Some(i), focused, hovered) {
            frame.rect_clipped(pill, RADIUS_ROW, color, clip);
        }

        let indent = row.x + INDENT;
        let cy = icon_center_y(app, row, app.fonts.ui);
        // 缩进参考线：每级一条，位于上级箭头的正下方，相邻行的参考线连成竖线。
        for level in 0..symbol.depth {
            let x = (indent + level as f32 * TREE_INDENT + 4.0).round();
            frame.rect_clipped(Rect::new(x, row.y, 1.0, row.h), 0.0, p.indent_guide, clip);
        }
        let x = indent + symbol.depth as f32 * TREE_INDENT;
        // 箭头在行内，先于整行记下：命中时按记下的先后取第一个。
        let band = pill.intersect(clip);
        if outline_has_children(items, i) {
            let open = match layout.turning {
                Some((turning, share)) if turning == i => share,
                _ if app.outline_collapsed(i) => 0.0,
                _ => 1.0,
            };
            let arrow_hovered = app.pointer.hover == Hover::Outline(OutlineTarget::Arrow(i));
            let color = if arrow_hovered { p.text } else { p.text_dim };
            icons::chevron_turned(frame, (x + 4.0, cy), 6.0, open * FRAC_PI_2, color, clip);
            let arrow = Rect::new(x - 4.0, band.y, 16.0, band.h).intersect(band);
            hits.push((arrow, OutlineTarget::Arrow(i)));
        }
        let (glyph, color) = symbol_look(p, symbol.kind);
        icons::symbol(frame, (x + 14.0 + 1.5, cy - 7.5), glyph, color, clip);

        let label_x = row.x + LABEL + symbol.depth as f32 * TREE_INDENT;
        let mut right = row.right() - 12.0;
        // PDF 的书签在行尾用小一号的次要色写出页码（从 1 起），名字让出这一段。
        if pages && symbol.line != usize::MAX {
            let number = (symbol.line + 1).to_string();
            let size = app.fonts.ui_small;
            let x = right - frame.measure(Font::ui(size), &number);
            label(frame, app, size, (x, row), &number, p.text_muted, clip);
            right = x - 8.0;
        }
        let room = (right - label_x).max(0.0);
        // Markdown 标题照原文写出 `#`，一眼看出级别。
        let marks = "#".repeat(usize::from(symbol.heading));
        let label = if marks.is_empty() {
            Cow::Borrowed(symbol.name.as_str())
        } else {
            Cow::Owned(format!("{marks} {}", symbol.name))
        };
        let name = ellipsize(frame, &label, app.fonts.ui, room);
        ui_text(frame, app, label_x, row, &name, p.text, clip);
        hits.push((band, OutlineTarget::Row(i)));
    }
    let scroll = app.panels.outline.scroll;
    draw_scrollbar(app, frame, ScrollArea::Outline, 0, list, scroll, content);
}

/// 返回符号种类的图标和颜色。
///
/// 颜色取语法高亮的颜色（函数用函数色、类型用内建类型色……），与编辑区里同类名字的颜色一致；
/// 标题和小节不是代码里的名字，用次要色。
fn symbol_look(p: &Palette, kind: SymbolKind) -> (SymbolGlyph, Color) {
    match kind {
        SymbolKind::Function | SymbolKind::Method => (SymbolGlyph::Cube, p.syntax_function),
        SymbolKind::Type => (SymbolGlyph::Card, p.syntax_builtin),
        SymbolKind::Module => (SymbolGlyph::Braces, p.syntax_keyword),
        SymbolKind::Variable => (SymbolGlyph::Field, p.syntax_property),
        SymbolKind::Heading => (SymbolGlyph::Text, p.text_muted),
        SymbolKind::Section => (SymbolGlyph::Brackets, p.text_muted),
    }
}
