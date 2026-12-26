//! Mayor's Desk UI: incoming dilemmas, timed active city modifiers, and Campaigns.

use super::Game;
use super::panels::{window, wrapped};
use crate::theme::{self, ACCENT, GOOD, MUTED, TEXT, heading, ui_font};
use egui::{Context, Pos2, RichText, Stroke, Ui, vec2};
use us_sim::Campaign;

#[derive(Default)]
pub struct EventsUi {
    pub open: bool,
    pub dilemma_hidden: bool,
    last_dilemma_id: u16,
}

impl Game {
    pub(super) fn dilemma_modal_ui(&mut self, ctx: &Context) {
        let Some((def, days_left)) = self.sim.pending_dilemma() else {
            self.events_ui.last_dilemma_id = 0;
            self.events_ui.dilemma_hidden = false;
            return;
        };
        if self.events_ui.last_dilemma_id != def.id {
            self.events_ui.last_dilemma_id = def.id;
            self.events_ui.dilemma_hidden = false;
        }
        if self.events_ui.dilemma_hidden {
            return;
        }
        let mut pick: Option<usize> = None;
        let mut later = false;
        theme::centered(ctx, "dilemma_modal", 20, |ui| {
            ui.set_max_width(420.0);
            ui.label(
                RichText::new("MAYOR'S DESK")
                    .font(ui_font(10.5))
                    .color(ACCENT),
            );
            ui.label(heading(def.title, 22.0));
            ui.add_space(4.0);
            wrapped(ui, def.body, 13.0, TEXT);
            ui.add_space(4.0);
            ui.label(
                RichText::new(format!("Expires in {days_left} days"))
                    .font(ui_font(11.0))
                    .color(MUTED),
            );
            ui.add_space(10.0);
            for (idx, choice) in def.choices.iter().enumerate() {
                let btn = egui::Button::new(
                    RichText::new(format!("{}\n{}", choice.label, choice.summary))
                        .font(ui_font(12.5))
                        .color(if idx == 0 { theme::LINE } else { TEXT }),
                )
                .fill(if idx == 0 { ACCENT } else { theme::PANEL_DARK })
                .stroke(Stroke::new(1.0, theme::LINE))
                .min_size(vec2(ui.available_width(), 44.0));
                if ui.add(btn).clicked() {
                    pick = Some(idx);
                }
                ui.add_space(6.0);
            }
            if ui
                .button(
                    RichText::new("Decide later")
                        .font(ui_font(11.5))
                        .color(MUTED),
                )
                .clicked()
            {
                later = true;
            }
        });
        if let Some(idx) = pick {
            match self.sim.choose_dilemma(idx) {
                Ok(msg) => self.toast(msg, false),
                Err(err) => self.toast(err, true),
            }
        } else if later {
            self.events_ui.dilemma_hidden = true;
        }
    }

    pub(super) fn initiatives_window_ui(&mut self, ctx: &Context) {
        if !self.events_ui.open {
            return;
        }
        let mut launch: Option<Campaign> = None;
        let screen = ctx.content_rect();
        let pos = Pos2::new((screen.right() - 340.0).max(16.0), 56.0);
        let closed = window(ctx, "initiatives", "City Initiatives", 320.0, pos, |ui| {
            let effects = self.sim.active_effects();
            if !effects.is_empty() {
                ui.label(
                    RichText::new("Active effects")
                        .font(ui_font(11.0))
                        .color(GOOD),
                );
                for eff in effects {
                    let left = (eff.expires_day - self.sim.day).max(0);
                    ui.label(
                        RichText::new(format!("• {} ({left}d left)", eff.label))
                            .font(ui_font(11.5))
                            .color(TEXT),
                    );
                }
                ui.add_space(8.0);
            }
            for c in Campaign::ALL {
                let cd = self.sim.campaign_cooldown_left(c);
                let can_pay = self.sim.can_afford(c.cost());
                ui.label(RichText::new(c.label()).font(ui_font(13.0)).color(TEXT));
                wrapped(ui, c.description(), 11.0, MUTED);
                let label = if cd > 0 {
                    format!("Cooling down ({cd}d)")
                } else {
                    format!("Launch (${}k)", c.cost() / 1000)
                };
                if ui
                    .add_enabled(
                        cd == 0 && can_pay,
                        egui::Button::new(
                            RichText::new(label).font(ui_font(11.5)).color(theme::LINE),
                        )
                        .fill(ACCENT),
                    )
                    .clicked()
                {
                    launch = Some(c);
                }
                ui.add_space(8.0);
            }
        });
        if closed {
            self.events_ui.open = false;
        }
        if let Some(c) = launch {
            match self.sim.launch_campaign(c) {
                Ok(()) => self.toast(format!("{} launched!", c.label()), false),
                Err(err) => self.toast(err, true),
            }
        }
    }

    pub(super) fn initiatives_button_ui(&mut self, ui: &mut Ui) {
        let has_dilemma = self.sim.pending_dilemma().is_some();
        let active_count = self.sim.active_effects().len();
        let text = if has_dilemma {
            "Decision!".to_string()
        } else if active_count > 0 {
            format!("Events ({active_count})")
        } else {
            "Events".to_string()
        };
        let active_fill = has_dilemma || self.events_ui.open;
        let fill = if active_fill {
            ACCENT
        } else {
            theme::PANEL_DARK
        };
        let fg = if active_fill { theme::LINE } else { TEXT };
        if ui
            .add(
                egui::Button::new(RichText::new(text).font(ui_font(11.5)).color(fg))
                    .fill(fill)
                    .min_size(vec2(0.0, 28.0)),
            )
            .clicked()
        {
            if has_dilemma && self.events_ui.dilemma_hidden {
                self.events_ui.dilemma_hidden = false;
            } else {
                self.events_ui.open = !self.events_ui.open;
            }
        }
    }
}
