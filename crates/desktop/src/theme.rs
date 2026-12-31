//! Look of the app: neutral greys with one accent colour. The comparison and the
//! test patches do not use the accent, because colours beside them would change
//! how the eye judges them.

use eframe::egui::accesskit::Role;
use eframe::egui::{
    self, Align2, Color32, CornerRadius, FontData, FontDefinitions, FontFamily, FontId, Rect, Response, RichText,
    Sense, Stroke, StrokeKind, Ui, WidgetInfo, pos2, vec2,
};
use std::sync::Arc;

pub const BACK: Color32 = Color32::from_gray(21);
pub const SIDE: Color32 = Color32::from_gray(14);
pub const CARD: Color32 = Color32::from_gray(31);
pub const RAISED: Color32 = Color32::from_gray(42);
pub const WELL: Color32 = Color32::from_gray(17);
pub const LINE: Color32 = Color32::from_gray(46);
pub const ACCENT: Color32 = Color32::from_rgb(74, 122, 255);
pub const TEXT: Color32 = Color32::from_gray(238);
pub const MUTED: Color32 = Color32::from_gray(160);
pub const GOOD: Color32 = Color32::from_rgb(98, 200, 130);
pub const WARN: Color32 = Color32::from_rgb(240, 184, 80);
pub const BAD: Color32 = Color32::from_rgb(244, 116, 108);

/// Heavier weight for headings and buttons.
pub fn strong(size: f32) -> FontId {
    FontId::new(size, FontFamily::Name("strong".into()))
}

pub fn apply(ctx: &egui::Context) {
    let mut fonts = FontDefinitions::default();
    // The system's own typeface, so the app looks at home on Windows.
    let mut add = |name: &str, files: &[&str], family: FontFamily| {
        let data = files.iter().find_map(|f| std::fs::read(f).ok());
        let list = fonts.families.entry(family).or_default();
        if let Some(d) = data {
            let mut font = FontData::from_owned(d);
            // Several weights in one file, only on the Mac.
            if !cfg!(windows) && name.ends_with("strong") {
                font.index = 10;
            }
            fonts.font_data.insert(name.into(), Arc::new(font));
            list.insert(0, name.into());
        }
    };
    let (regular, bold) = if cfg!(windows) {
        (["C:\\Windows\\Fonts\\segoeui.ttf"], ["C:\\Windows\\Fonts\\seguisb.ttf"])
    } else {
        (
            ["/System/Library/Fonts/HelveticaNeue.ttc"],
            ["/System/Library/Fonts/HelveticaNeue.ttc"],
        )
    };
    add("system", &regular, FontFamily::Proportional);
    add("system-strong", &bold, FontFamily::Name("strong".into()));
    // Whatever is missing falls back to the built-in fonts.
    let rest = fonts.families[&FontFamily::Proportional].clone();
    fonts
        .families
        .entry(FontFamily::Name("strong".into()))
        .or_default()
        .extend(rest);
    ctx.set_fonts(fonts);

    ctx.set_theme(egui::Theme::Dark);
    ctx.all_styles_mut(|s| {
        s.spacing.item_spacing = vec2(10.0, 8.0);
        s.spacing.button_padding = vec2(14.0, 8.0);
        s.spacing.interact_size.y = 34.0;
        s.spacing.scroll.floating = true;
        s.interaction.selectable_labels = false;
        for (style, font) in s.text_styles.iter_mut() {
            font.size = match style {
                egui::TextStyle::Heading => 24.0,
                egui::TextStyle::Small => 12.5,
                _ => 14.5,
            };
        }
        let v = &mut s.visuals;
        v.panel_fill = BACK;
        v.window_fill = CARD;
        v.extreme_bg_color = WELL;
        v.override_text_color = Some(TEXT);
        v.selection.bg_fill = Color32::from_gray(88);
        v.selection.stroke = Stroke::new(1.0, TEXT);
        v.slider_trailing_fill = true;
        let w = &mut v.widgets;
        for (state, fill, line) in [
            (&mut w.inactive, 48, 58),
            (&mut w.hovered, 60, 76),
            (&mut w.active, 70, 96),
            (&mut w.open, 60, 76),
        ] {
            state.bg_fill = Color32::from_gray(fill);
            state.weak_bg_fill = Color32::from_gray(fill);
            state.bg_stroke = Stroke::new(1.0, Color32::from_gray(line));
            state.corner_radius = CornerRadius::same(8);
            state.expansion = 0.0;
        }
        w.noninteractive.bg_stroke = Stroke::new(1.0, LINE);
    });
}

pub fn card<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    egui::Frame::new()
        .fill(CARD)
        .corner_radius(14)
        .inner_margin(18)
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            add(ui)
        })
        .inner
}

pub fn heading(ui: &mut Ui, text: &str) {
    ui.label(RichText::new(text).font(strong(26.0)));
}

pub fn section(ui: &mut Ui, text: &str) {
    ui.label(RichText::new(text).font(strong(15.5)));
}

pub fn muted(ui: &mut Ui, text: impl Into<String>) {
    ui.colored_label(MUTED, text.into());
}

/// The one most likely next step on a page.
pub fn primary(ui: &mut Ui, text: &str) -> Response {
    let label = RichText::new(text).font(strong(14.5)).color(Color32::WHITE);
    ui.scope(|ui| {
        let w = &mut ui.visuals_mut().widgets;
        for (state, light) in [(&mut w.inactive, 0.0), (&mut w.hovered, 0.12), (&mut w.active, -0.15)] {
            state.weak_bg_fill = ACCENT.lerp_to_gamma(
                if light < 0.0 { Color32::BLACK } else { Color32::WHITE },
                f32::abs(light),
            );
            state.bg_stroke = Stroke::NONE;
        }
        ui.add(egui::Button::new(label))
    })
    .inner
}

/// An on/off switch. The text beside it is for screen readers and tests.
pub fn switch(ui: &mut Ui, on: &mut bool, name: &str) -> Response {
    let track = vec2(44.0, 24.0);
    let (rect, mut response) = ui.allocate_exact_size(track, Sense::click());
    if response.clicked() {
        *on = !*on;
        response.mark_changed();
    }
    let (enabled, state) = (ui.is_enabled(), *on);
    response.widget_info(|| WidgetInfo::selected(Role::CheckBox, enabled, state, name));
    let t = ui.ctx().animate_bool_responsive(response.id, *on);
    let near = response.hovered() || response.has_focus();
    let off = Color32::from_gray(if near { 78 } else { 64 });
    let p = ui.painter();
    p.rect_filled(rect, 12.0, off.lerp_to_gamma(ACCENT, t));
    if response.has_focus() {
        p.rect_stroke(rect.expand(2.0), 14.0, Stroke::new(1.0, TEXT), StrokeKind::Outside);
    }
    let x = egui::lerp(rect.left() + 12.0..=rect.right() - 12.0, t);
    p.circle_filled(
        pos2(x, rect.center().y),
        8.5,
        Color32::from_gray(if *on { 255 } else { 205 }),
    );
    response
}

/// A group of settings, one below the other.
pub fn rows<R>(ui: &mut Ui, add: impl FnOnce(&mut Ui) -> R) -> R {
    egui::Frame::new()
        .fill(CARD)
        .corner_radius(14)
        .inner_margin(egui::Margin::symmetric(18, 4))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing.y = 0.0;
            add(ui)
        })
        .inner
}

/// One setting: what it is on the left, its control on the right.
pub fn setting<R>(ui: &mut Ui, title: &str, detail: &str, add: impl FnOnce(&mut Ui) -> R) -> R {
    let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 54.0), Sense::hover());
    if rect.top() > ui.min_rect().top() + 1.0 {
        ui.painter().hline(rect.x_range(), rect.top(), Stroke::new(1.0, LINE));
    }
    let right = egui::Layout::right_to_left(egui::Align::Center);
    // A child of its own, because a scope would move the next row up.
    let mut child = ui.new_child(egui::UiBuilder::new().max_rect(rect).layout(right));
    let result = add(&mut child);
    let room = (child.min_rect().left() - rect.left() - 16.0).max(60.0);
    let line = |text: &str, font: FontId, ink| {
        let mut job = egui::text::LayoutJob::simple(text.into(), font, ink, room);
        job.wrap.max_rows = 1;
        job.wrap.break_anywhere = true;
        ui.painter().layout_job(job)
    };
    let title = line(title, strong(14.5), TEXT);
    let detail = (!detail.is_empty()).then(|| line(detail, FontId::proportional(13.0), MUTED));
    let high = title.size().y + detail.as_ref().map_or(0.0, |d| d.size().y + 2.0);
    let top = rect.center().y - high / 2.0;
    if let Some(d) = detail {
        let at = pos2(rect.left(), top + title.size().y + 2.0);
        ui.painter().galley(at, d, MUTED);
    }
    ui.painter().galley(pos2(rect.left(), top), title, TEXT);
    result
}

/// Something the user should know, with room for a button.
pub fn banner<R>(ui: &mut Ui, color: Color32, text: &str, add: impl FnOnce(&mut Ui) -> R) -> R {
    let back = CARD.lerp_to_gamma(color, 0.10);
    egui::Frame::new()
        .fill(back)
        .stroke(Stroke::new(1.0, CARD.lerp_to_gamma(color, 0.35)))
        .corner_radius(12)
        .inner_margin(egui::Margin::symmetric(16, 11))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().interact_size.y = 0.0;
            ui.label(text);
            add(ui)
        })
        .inner
}

/// One of several choices that need a sentence each.
pub fn option(ui: &mut Ui, chosen: bool, title: &str, detail: &str) -> Response {
    let width = ui.available_width();
    let (left, edge) = (46.0, 12.0);
    let head = ui.painter().layout_no_wrap(title.into(), strong(14.5), TEXT);
    let font = FontId::proportional(13.0);
    let body = ui.painter().layout(detail.into(), font, MUTED, width - left - edge);
    let high = head.size().y + body.size().y + 3.0 + 2.0 * edge;
    let (rect, response) = ui.allocate_exact_size(vec2(width, high), Sense::click());
    response.widget_info(|| WidgetInfo::selected(Role::RadioButton, true, chosen, title));
    let p = ui.painter();
    let (fill, line) = match chosen {
        true => (CARD.lerp_to_gamma(ACCENT, 0.14), Stroke::new(1.5, ACCENT)),
        false if response.hovered() || response.has_focus() => (RAISED, Stroke::new(1.0, Color32::from_gray(80))),
        false => (Color32::from_gray(37), Stroke::new(1.0, LINE)),
    };
    p.rect(rect, 10.0, fill, line, StrokeKind::Inside);
    let dot = pos2(rect.left() + 24.0, rect.center().y);
    if chosen {
        p.circle_filled(dot, 8.0, ACCENT);
        p.circle_filled(dot, 3.5, Color32::WHITE);
    } else {
        p.circle_stroke(dot, 7.5, Stroke::new(1.5, Color32::from_gray(120)));
    }
    let at = pos2(rect.left() + left, rect.top() + edge);
    p.galley(pos2(at.x, at.y + head.size().y + 3.0), body, MUTED);
    p.galley(at, head, TEXT);
    response
}

#[derive(Clone, Copy)]
pub enum Icon {
    Sun,
    Help,
    Update,
}

/// An entry of the sidebar.
pub fn nav(ui: &mut Ui, chosen: bool, icon: Icon, text: &str) -> Response {
    let (rect, response) = ui.allocate_exact_size(vec2(ui.available_width(), 38.0), Sense::click());
    response.widget_info(|| WidgetInfo::selected(Role::Button, true, chosen, text));
    side_back(ui, rect, chosen, &response);
    let ink = if chosen || response.hovered() { TEXT } else { MUTED };
    let line = Stroke::new(1.6, ink);
    let c = pos2(rect.left() + 24.0, rect.center().y);
    let p = ui.painter();
    match icon {
        Icon::Sun => {
            p.circle_stroke(c, 3.6, line);
            for i in 0..8 {
                let d = egui::Vec2::angled(i as f32 * std::f32::consts::FRAC_PI_4);
                p.line_segment([c + d * 6.0, c + d * 8.4], line);
            }
        }
        Icon::Help => {
            p.circle_stroke(c, 8.0, line);
            p.text(c, Align2::CENTER_CENTER, "?", strong(11.5), ink);
        }
        Icon::Update => {
            p.line_segment([c - vec2(0.0, 7.5), c + vec2(0.0, 3.0)], line);
            p.line_segment([c + vec2(-4.0, -1.0), c + vec2(0.0, 3.2)], line);
            p.line_segment([c + vec2(4.0, -1.0), c + vec2(0.0, 3.2)], line);
            p.line_segment([c + vec2(-6.5, 7.2), c + vec2(6.5, 7.2)], line);
        }
    }
    let font = if chosen {
        strong(14.0)
    } else {
        FontId::proportional(14.0)
    };
    p.text(pos2(rect.left() + 44.0, c.y), Align2::LEFT_CENTER, text, font, ink);
    response
}

/// Background of an entry of the sidebar.
pub fn side_back(ui: &Ui, rect: Rect, chosen: bool, response: &Response) {
    let near = response.hovered() || response.has_focus();
    if chosen || near {
        let gray = if chosen { 36 } else { 25 };
        ui.painter().rect_filled(rect, 10.0, Color32::from_gray(gray));
    }
    if chosen {
        let high = (rect.height() * 0.42).max(16.0);
        let bar = Rect::from_center_size(pos2(rect.left() + 2.0, rect.center().y), vec2(3.0, high));
        ui.painter().rect_filled(bar, 1.5, ACCENT);
    }
}

/// A label on a picture.
pub fn pill(ui: &Ui, at: egui::Pos2, dot: Option<Color32>, text: &str) -> Rect {
    let galley = ui.painter().layout_no_wrap(text.into(), strong(13.0), TEXT);
    let lead = if dot.is_some() { 16.0 } else { 0.0 };
    let size = vec2(galley.size().x + lead + 24.0, 30.0);
    let rect = Rect::from_min_size(pos2(at.x, at.y - size.y), size);
    let p = ui.painter();
    p.rect_filled(rect, 15.0, Color32::from_black_alpha(190));
    if let Some(color) = dot {
        p.circle_filled(pos2(rect.left() + 16.0, rect.center().y), 4.0, color);
    }
    let y = rect.center().y - galley.size().y / 2.0;
    p.galley(pos2(rect.left() + 12.0 + lead, y), galley, TEXT);
    rect
}

/// A tick in a circle, for something that went well.
pub fn tick(ui: &mut Ui) {
    let (rect, _) = ui.allocate_exact_size(egui::Vec2::splat(44.0), Sense::hover());
    let (c, p) = (rect.center(), ui.painter());
    p.circle_filled(c, 22.0, BACK.lerp_to_gamma(GOOD, 0.22));
    let line = Stroke::new(3.0, GOOD);
    p.line_segment([c + vec2(-8.5, 0.5), c + vec2(-2.5, 6.5)], line);
    p.line_segment([c + vec2(-2.5, 6.5), c + vec2(9.0, -6.0)], line);
}

/// A numbered step.
pub fn step(ui: &mut Ui, number: usize, title: &str, detail: &str) {
    ui.horizontal_top(|ui| {
        let (rect, _) = ui.allocate_exact_size(egui::Vec2::splat(28.0), Sense::hover());
        ui.painter().circle_filled(rect.center(), 14.0, RAISED);
        let text = number.to_string();
        ui.painter()
            .text(rect.center(), Align2::CENTER_CENTER, text, strong(13.5), TEXT);
        ui.add_space(4.0);
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 3.0;
            section(ui, title);
            muted(ui, detail);
        });
    });
}

/// A few choices side by side. Returns true when the choice changed.
pub fn choices<T: PartialEq + Copy>(ui: &mut Ui, value: &mut T, options: &[(T, &str)]) -> bool {
    let font = FontId::proportional(14.0);
    let texts: Vec<_> = options
        .iter()
        .map(|(_, t)| ui.painter().layout_no_wrap((*t).into(), font.clone(), TEXT))
        .collect();
    let widths: Vec<f32> = texts.iter().map(|g| g.size().x + 26.0).collect();
    let size = vec2(widths.iter().sum::<f32>() + 6.0, 34.0);
    let (rect, whole) = ui.allocate_exact_size(size, Sense::hover());
    ui.painter()
        .rect(rect, 8.0, WELL, Stroke::new(1.0, LINE), StrokeKind::Inside);
    let mut x = rect.left() + 3.0;
    let mut changed = false;
    for (i, galley) in texts.into_iter().enumerate() {
        let cell = Rect::from_min_size(pos2(x, rect.top() + 3.0), vec2(widths[i], 28.0));
        x += widths[i];
        let (option, text) = options[i];
        let r = ui.interact(cell, whole.id.with(i), Sense::click());
        if r.clicked() && *value != option {
            *value = option;
            changed = true;
        }
        let (enabled, chosen) = (ui.is_enabled(), *value == option);
        r.widget_info(|| WidgetInfo::selected(Role::RadioButton, enabled, chosen, text));
        if chosen {
            ui.painter().rect_filled(cell, 6.0, Color32::from_gray(66));
        }
        if r.has_focus() {
            let line = Stroke::new(1.0, MUTED);
            ui.painter().rect_stroke(cell, 6.0, line, StrokeKind::Inside);
        }
        let color = if chosen || r.hovered() { TEXT } else { MUTED };
        let at = Align2::CENTER_CENTER.align_size_within_rect(galley.size(), cell).min;
        ui.painter().galley_with_override_text_color(at, galley, color);
    }
    changed
}
