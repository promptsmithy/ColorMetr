//! Full-screen picture with one calibration on the left and another on the right.
//!
//! A graphics card has one colour table for the whole screen, so the two halves
//! are made here instead: the table is set to neutral, and each half is drawn
//! with its own correction already applied.

use colormetr_core::calib::{self, Ramp};
use colormetr_core::math::{self, Mat3};
use eframe::egui::{
    self, Align2, Color32, ColorImage, FontId, Rect, Sense, Stroke, TextureHandle, TextureOptions, pos2, vec2,
};
use image::RgbImage;

const BAR: f32 = 64.0;

/// Colours where a cast or a wrong brightness curve is easiest to notice.
const ROWS: [(&str, [u8; 3]); 10] = [
    ("White", [255, 255, 255]),
    ("Light grey", [200, 200, 200]),
    ("Grey", [140, 140, 140]),
    ("Dark grey", [85, 85, 85]),
    ("Very dark grey", [40, 40, 40]),
    ("Light skin", [240, 200, 176]),
    ("Dark skin", [130, 84, 62]),
    ("Sky", [118, 170, 220]),
    ("Leaves", [92, 130, 66]),
    ("Wood", [168, 122, 78]),
];

/// A colour table, and the matrix that tones down strong colours.
pub type Correction = (Ramp, Option<Mat3>);

fn through((ramp, mix): &Correction, rgb: [u8; 3]) -> Color32 {
    let mut v = rgb.map(|x| x as f64 / 255.0);
    if let Some(m) = mix {
        v = calib::mixed(m, v);
    }
    let [r, g, b] = ramp.at(v).map(|x| (x * 255.0).round() as u8);
    Color32::from_rgb(r, g, b)
}

/// The built-in test picture, see `examples/render_scene.rs`.
const SCENE: &[u8] = include_bytes!("../../../assets/scene.jpg");

#[derive(Clone, Copy, PartialEq)]
enum Page {
    Picture,
    Colours,
}

/// One that can be put on either side.
pub struct Item {
    pub name: String,
    pub detail: String,
    pub correction: Correction,
}

pub struct Compare {
    items: Vec<Item>,
    /// Which of them is on the left and on the right.
    pub sides: [usize; 2],
    /// The test picture; `None` if it could not be loaded.
    picture: Option<RgbImage>,
    /// The picture as `sides` show it.
    drawn: [Option<(usize, TextureHandle)>; 2],
    page: Page,
    split: f32,
}

fn load() -> Option<RgbImage> {
    let picture = image::load_from_memory_with_format(SCENE, image::ImageFormat::Jpeg);
    Some(picture.ok()?.into_rgb8())
}

/// The picture as a display with this correction would show it.
fn corrected(ctx: &egui::Context, picture: &RgbImage, c: &Correction) -> TextureHandle {
    let size = [picture.width() as usize, picture.height() as usize];
    // Tables are much faster than converting each pixel.
    const FINE: usize = 4096;
    let linear: [f64; 256] = std::array::from_fn(|i| calib::Curve::Srgb.linear(i as f64 / 255.0));
    let plain = (c.0.clone(), None);
    let table: [[u8; 256]; 3] =
        std::array::from_fn(|k| std::array::from_fn(|i| through(&plain, [i as u8; 3]).to_array()[k]));
    let fine: Vec<[u8; 3]> = (0..=FINE)
        .map(|i| c.0.at([calib::srgb_signal(i as f64 / FINE as f64); 3]))
        .map(|v| v.map(|x| (x * 255.0).round() as u8))
        .collect();
    let data: Vec<u8> = picture
        .pixels()
        .flat_map(|p| match &c.1 {
            None => [0, 1, 2].map(|k| table[k][p.0[k] as usize]),
            Some(m) => {
                let v = math::mul(m, p.0.map(|x| linear[x as usize]));
                [0, 1, 2].map(|k| fine[(v[k].clamp(0.0, 1.0) * FINE as f64).round() as usize][k])
            }
        })
        .collect();
    ctx.load_texture("scene", ColorImage::from_rgb(size, &data), TextureOptions::LINEAR)
}

/// The test picture in a small size, for the main window.
pub fn thumbnail(ctx: &egui::Context) -> Option<TextureHandle> {
    let picture = image::load_from_memory_with_format(SCENE, image::ImageFormat::Jpeg).ok()?;
    let small = picture.thumbnail(1280, 720).into_rgb8();
    let size = [small.width() as usize, small.height() as usize];
    let data = ColorImage::from_rgb(size, small.as_raw());
    Some(ctx.load_texture("thumbnail", data, TextureOptions::LINEAR))
}

impl Compare {
    pub fn new(items: Vec<Item>, sides: [usize; 2]) -> Self {
        let picture = load();
        let page = if picture.is_some() {
            Page::Picture
        } else {
            Page::Colours
        };
        Compare {
            items,
            sides,
            picture,
            drawn: [None, None],
            page,
            split: 0.5,
        }
    }

    /// What is on the left and on the right, for the log.
    pub fn describe(&self) -> String {
        let [left, right] = self.sides.map(|i| &self.items[i]);
        format!(
            "left {} ({}), right {} ({})",
            left.name, left.detail, right.name, right.detail
        )
    }

    fn draw(&mut self, ctx: &egui::Context) {
        let Some(picture) = &self.picture else { return };
        for (side, drawn) in self.sides.into_iter().zip(&mut self.drawn) {
            if drawn.as_ref().is_none_or(|(i, _)| *i != side) {
                *drawn = Some((side, corrected(ctx, picture, &self.items[side].correction)));
            }
        }
    }

    /// List to choose what a side shows.
    fn picker(&mut self, ui: &mut egui::Ui, side: usize, at: Rect) {
        ui.scope_builder(egui::UiBuilder::new().max_rect(at), |ui| {
            ui.spacing_mut().interact_size.y = at.height();
            egui::ComboBox::from_id_salt(("side", side))
                .width(at.width())
                .truncate()
                .selected_text(&self.items[self.sides[side]].name)
                .show_ui(ui, |ui| {
                    ui.style_mut().wrap_mode = Some(egui::TextWrapMode::Extend);
                    for (i, item) in self.items.iter().enumerate() {
                        let text = format!("{}\n{}", item.name, item.detail);
                        ui.selectable_value(&mut self.sides[side], i, text);
                    }
                });
        });
    }

    /// Draws the comparison. Returns true when the user closes it.
    pub fn show(&mut self, ui: &mut egui::Ui) -> bool {
        // Space must not press a button that was clicked before.
        ui.memory_mut(|m| {
            if let Some(id) = m.focused() {
                m.surrender_focus(id);
            }
        });
        self.draw(ui.ctx());
        // Esc closes an open list first.
        let list_open = egui::Popup::is_any_open(ui.ctx());
        let area = ui.max_rect();
        let content = Rect::from_min_max(pos2(area.left(), area.top() + BAR), area.max);
        let mouse = ui.interact(content, ui.scope_id().with("divider"), Sense::click_and_drag());
        if let Some(p) = mouse.interact_pointer_pos() {
            self.split = ((p.x - area.left()) / area.width()).clamp(0.0, 1.0);
        }
        mouse.on_hover_cursor(egui::CursorIcon::ResizeHorizontal);
        let all_left = ui.input(|i| i.key_down(egui::Key::Space));
        let x = if all_left {
            area.right()
        } else {
            area.left() + area.width() * self.split
        };

        ui.painter().rect_filled(area, 0.0, Color32::BLACK);
        let left = Rect::from_min_max(content.min, pos2(x, content.bottom()));
        let right = Rect::from_min_max(pos2(x, content.top()), content.max);
        match (&self.drawn, self.page) {
            ([Some((_, before)), Some((_, after))], Page::Picture) => {
                // Fill the space, cutting off what does not fit.
                let size = before.resolution_vec2();
                let scale = (content.width() / size.x).max(content.height() / size.y);
                let place = Rect::from_center_size(content.center(), size * scale);
                let whole = Rect::from_min_max(pos2(0.0, 0.0), pos2(1.0, 1.0));
                for (clip, half) in [(left, before), (right, after)] {
                    ui.painter()
                        .with_clip_rect(clip)
                        .image(half.id(), place, whole, Color32::WHITE);
                }
            }
            _ => self.rows(ui, left, right),
        }

        let middle = area.top() + BAR / 2.0;
        let wide = (area.width() / 2.0 - 256.0).clamp(120.0, 280.0);
        let place = |x: f32| Rect::from_min_size(pos2(x, middle - 19.0), vec2(wide, 38.0));
        self.picker(ui, 0, place(area.left() + 16.0));
        if !all_left {
            self.picker(ui, 1, place(area.right() - 124.0 - wide));
            // Only in the bar: a line through the picture would hide small differences.
            ui.painter().vline(
                x,
                content.top() - 10.0..=content.top(),
                Stroke::new(4.0, Color32::WHITE),
            );
        }
        if area.width() > 1550.0 {
            ui.painter().text(
                pos2(area.center().x + 126.0, middle),
                Align2::LEFT_CENTER,
                "Drag the middle. Hold Space for left only.",
                FontId::proportional(14.0),
                Color32::from_gray(170),
            );
        }
        let mut button = |x: f32, width: f32, label: &str, active: bool| {
            let at = Rect::from_center_size(pos2(x, middle), vec2(width, 38.0));
            ui.put(at, egui::Button::new(label).selected(active)).clicked()
        };
        let c = area.center().x;
        if self.picture.is_some() {
            if button(c - 58.0, 108.0, "Picture", self.page == Page::Picture) {
                self.page = Page::Picture;
            }
            if button(c + 58.0, 108.0, "Colours", self.page == Page::Colours) {
                self.page = Page::Colours;
            }
        }
        button(area.right() - 64.0, 92.0, "Close", false)
            || (!list_open && ui.input(|i| i.key_pressed(egui::Key::Escape)))
    }

    fn rows(&self, ui: &egui::Ui, left: Rect, right: Rect) {
        let height = left.height() / ROWS.len() as f32;
        for (i, (name, rgb)) in ROWS.into_iter().enumerate() {
            let y = left.top() + height * i as f32..=left.top() + height * (i + 1) as f32;
            for (half, correction) in [(left, self.sides[0]), (right, self.sides[1])] {
                ui.painter().rect_filled(
                    Rect::from_x_y_ranges(half.x_range(), y.clone()),
                    0.0,
                    through(&self.items[correction].correction, rgb),
                );
            }
            let bright = rgb.iter().map(|c| *c as u32).sum::<u32>() > 380;
            let ink = if bright {
                Color32::from_black_alpha(150)
            } else {
                Color32::from_white_alpha(150)
            };
            let at = pos2(left.left() + 20.0, (y.start() + y.end()) / 2.0);
            ui.painter()
                .text(at, Align2::LEFT_CENTER, name, FontId::proportional(14.0), ink);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn halves_match_what_the_display_would_show() {
        let mut ramp = Ramp::identity();
        ramp.0[0].iter_mut().for_each(|x| *x /= 2);
        assert_eq!(
            through(&(Ramp::identity(), None), [200, 100, 50]),
            Color32::from_rgb(200, 100, 50)
        );
        let halved = (ramp, None);
        assert_eq!(through(&halved, [200, 100, 50]), Color32::from_rgb(100, 100, 50));
        let mix = [[0.8, 0.2, 0.0], [0.05, 0.95, 0.0], [0.0, 0.1, 0.9]];
        let toned = (Ramp::identity(), Some(mix));
        assert_eq!(through(&toned, [120; 3]), Color32::from_gray(120));
        let [r, g, b, _] = through(&toned, [255, 0, 0]).to_array();
        assert!(r < 255 && g > 40 && b == 0);
    }

    #[test]
    fn the_built_in_picture_loads() {
        let id = (
            Ramp::identity(),
            Some([[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]]),
        );
        let picture = load().unwrap();
        let drawn = corrected(&egui::Context::default(), &picture, &id);
        assert_eq!(
            drawn.resolution(),
            [picture.width() as usize, picture.height() as usize]
        );
    }
}
