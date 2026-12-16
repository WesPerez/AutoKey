//! Shared inline position editor. A position means the final one-based row,
//! even when the move crosses other items or the list contains duplicates.
use super::theme;
use egui::{vec2, Align, Id, Key, Rect, RichText, Sense, TextEdit, Ui};

#[derive(Default)]
pub(crate) struct OrderEditor {
    active: Option<Id>,
    value: String,
    request_focus: bool,
}

impl OrderEditor {
    pub(crate) fn editing(&self) -> bool {
        self.active.is_some()
    }

    pub(crate) fn clear(&mut self) {
        *self = Self::default();
    }

    /// The parent scopes each item with push_id, including repeated keys.
    pub(crate) fn show(&mut self, ui: &mut Ui, index: usize, count: usize) -> Option<usize> {
        let (rect, _) =
            ui.allocate_exact_size(vec2(42., ui.spacing().interact_size.y), Sense::hover());
        let padding = ui.spacing().button_padding.x;
        ui.spacing_mut().button_padding.x = 3.;
        let position = self.at(ui, rect, index, count);
        ui.spacing_mut().button_padding.x = padding;
        position
    }

    pub(crate) fn at(
        &mut self,
        ui: &mut Ui,
        rect: Rect,
        index: usize,
        count: usize,
    ) -> Option<usize> {
        let id = ui.id().with("edit-position");
        let size = if rect.height() < 20. { 11. } else { 12. };
        if self.active != Some(id) {
            let label = RichText::new(format!("#{}", index + 1))
                .size(size)
                .color(theme::ACCENT_BLUE_DARK);
            let response = ui.put(
                rect,
                egui::Button::new(label)
                    .wrap_mode(egui::TextWrapMode::Extend)
                    .fill(theme::CARD_BG)
                    .stroke(egui::Stroke::new(1., theme::CONTROL_EDGE))
                    .rounding(5.),
            );
            if response
                .on_hover_cursor(egui::CursorIcon::Text)
                .on_hover_text(format!(
                    "点击输入序号 1–{count}，回车或点击别处确认，Esc 取消"
                ))
                .clicked()
            {
                self.active = Some(id);
                self.value.clear();
                self.request_focus = true;
                ui.ctx().request_repaint();
            }
            return None;
        }
        if !ui.is_enabled() {
            self.clear();
            return None;
        }
        let edit = ui.put(
            rect,
            TextEdit::singleline(&mut self.value)
                .id(id)
                .font(egui::FontId::proportional(size))
                .margin(vec2(2., 0.))
                .horizontal_align(Align::Center)
                .vertical_align(Align::Center)
                .desired_width(rect.width() - 4.),
        );
        // AccessKit must see the text node in this frame before receiving focus.
        if std::mem::take(&mut self.request_focus) {
            edit.request_focus();
        } else if !edit.has_focus() && !edit.lost_focus() {
            // A hidden tab or replaced editor may have already dropped focus.
            self.clear();
            ui.ctx().request_repaint();
            return None;
        }
        self.value.retain(|c| c.is_ascii_digit());
        // egui may already have surrendered focus on Escape or Enter.
        let cancel = ui.input(|i| i.key_pressed(Key::Escape));
        if cancel || edit.lost_focus() || ui.input(|i| i.key_pressed(Key::Enter)) {
            edit.surrender_focus();
            self.active = None;
            ui.ctx().request_repaint();
            if !cancel && !self.value.is_empty() {
                let number = self.value.parse::<usize>().unwrap_or(usize::MAX);
                let to = number.clamp(1, count) - 1;
                return (to != index).then_some(to);
            }
        }
        None
    }
}

pub(crate) fn move_item<T>(items: &mut [T], from: usize, to: usize) {
    if from < to {
        items[from..=to].rotate_left(1);
    } else if from > to {
        items[to..=from].rotate_right(1);
    }
}
