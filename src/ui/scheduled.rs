//! Desktop-native one-off scheduling dialogs, with local calendar controls
//! and a remembered personal shortcut. No local send timer.

use crate::app::App;
use crate::i18n::Locale;
use crate::model::Action;
use crate::theme::{self, Icon};

fn tr(locale: Locale, en: &'static str, it: &'static str) -> &'static str {
    if locale == Locale::Italian { it } else { en }
}

fn heading(app: &mut App, ui: &mut egui::Ui, label: &str) {
    let palette = app.palette;
    ui.horizontal(|ui| {
        theme::icon(ui, Icon::Clock, 20.0, palette.accent);
        theme::text(ui, label, theme::bold(18.0), palette.text);
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            if ui.add(egui::Button::new("×")).clicked() {
                app.actions.push(Action::CloseDialog);
            }
        });
    });
}

pub fn compose(app: &mut App, ui: &mut egui::Ui, chat: &str) {
    let locale = app.locale;
    let palette = app.palette;
    let pending = app.schedule_pending.is_some();
    heading(
        app,
        ui,
        tr(locale, "Schedule message", "Programma messaggio"),
    );
    theme::text(
        ui,
        tr(
            locale,
            "WhatsApp sends the message at the chosen time, even if ZapFast is closed.",
            "WhatsApp invia all'orario scelto, anche con ZapFast chiuso.",
        ),
        theme::regular(12.5),
        palette.secondary,
    );
    let account = app.account().id.clone();
    let now = crate::util::now();

    ui.add_enabled_ui(!pending, |ui| {
        use crate::bidi::TextEditExt as _;
        ui.add(
            egui::TextEdit::multiline(&mut app.schedule_form.text)
                .id_salt("native-schedule-text")
                .desired_rows(3)
                .desired_width(f32::INFINITY)
                .bidi_hint_text(
                    ui,
                    tr(locale, "Write a message", "Scrivi un messaggio"),
                    egui::TextStyle::Body,
                ),
        );
        theme::text(
            ui,
            tr(locale, "Quick times", "Scorciatoie"),
            theme::medium(13.5),
            palette.text,
        );
        ui.horizontal_wrapped(|ui| {
            if theme::soft_button(ui, &palette, None, "+30 min", false).clicked() {
                app.schedule_form.relative(now, 30);
            }
            if theme::soft_button(ui, &palette, None, "+1 h", false).clicked() {
                app.schedule_form.relative(now, 60);
            }
            if theme::soft_button(
                ui,
                &palette,
                None,
                tr(locale, "Tomorrow 09:00", "Domani 09:00"),
                false,
            )
            .clicked()
            {
                app.schedule_form.tomorrow_morning();
            }
        });
        ui.horizontal(|ui| {
            theme::text(
                ui,
                tr(locale, "My shortcut", "La mia scorciatoia"),
                theme::regular(13.0),
                palette.secondary,
            );
            ui.add(
                egui::DragValue::new(&mut app.schedule_form.custom_minutes)
                    .range(10..=20_160)
                    .suffix(" min"),
            );
            if theme::soft_button(
                ui,
                &palette,
                None,
                tr(locale, "Use & save", "Usa e salva"),
                false,
            )
            .clicked()
            {
                let minutes = app.schedule_form.custom_minutes;
                app.schedule_form.relative(now, minutes);
                app.actions.push(Action::SetSchedulePreset {
                    account: account.clone(),
                    minutes,
                });
            }
        });
        ui.separator();
        theme::text(
            ui,
            tr(locale, "Date and local time", "Data e ora locale"),
            theme::medium(13.5),
            palette.text,
        );
        ui.horizontal_wrapped(|ui| {
            let selected = app.schedule_form.date.clone();
            egui::ComboBox::from_id_salt("native-schedule-date")
                .selected_text(selected)
                .show_ui(ui, |ui| {
                    let mut day = crate::util::today();
                    for i in 0..=14 {
                        let value = day.to_string();
                        let label = if i == 0 {
                            format!("{} · {value}", tr(locale, "Today", "Oggi"))
                        } else if i == 1 {
                            format!("{} · {value}", tr(locale, "Tomorrow", "Domani"))
                        } else {
                            value.clone()
                        };
                        ui.selectable_value(&mut app.schedule_form.date, value, label);
                        let Ok(next) = day.tomorrow() else {
                            break;
                        };
                        day = next;
                    }
                });
            ui.add(
                egui::DragValue::new(&mut app.schedule_form.hour)
                    .range(0..=23)
                    .suffix(" h"),
            );
            ui.add(
                egui::DragValue::new(&mut app.schedule_form.minute)
                    .range(0..=59)
                    .suffix(" min"),
            );
        });
        theme::text(
            ui,
            tr(
                locale,
                "Allowed window: 10 minutes to 14 days. The account's server limits also apply.",
                "Finestra: da 10 minuti a 14 giorni. Valgono anche i limiti dell'account.",
            ),
            theme::regular(12.0),
            palette.dim,
        );
    });

    if let Some(error) = &app.schedule_form.error {
        theme::text(ui, error, theme::regular(12.0), palette.secondary);
    }
    ui.separator();
    ui.horizontal_wrapped(|ui| {
        if theme::soft_button(ui, &palette, None, tr(locale, "Close", "Chiudi"), false).clicked() {
            app.actions.push(Action::CloseDialog);
        }
        let label = if pending {
            tr(locale, "Waiting for WhatsApp…", "In attesa di WhatsApp…").to_owned()
        } else {
            format!(
                "{} {:02}:{:02}",
                tr(locale, "Schedule at", "Programma alle"),
                app.schedule_form.hour,
                app.schedule_form.minute
            )
        };
        let ready = !pending && app.is_connected() && !app.schedule_form.text.trim().is_empty();
        ui.add_enabled_ui(ready, |ui| {
            if theme::pill_button(ui, &palette, &label, true).clicked() {
                match app.schedule_form.timestamp().and_then(|at| {
                    crate::scheduling::validate(&app.schedule_form.text, now, at).map(|()| at)
                }) {
                    Ok(at) => {
                        app.schedule_form.error = None;
                        app.actions.push(Action::ScheduleDraft {
                            account: account.clone(),
                            chat: chat.to_owned(),
                            at,
                        });
                    }
                    Err(error) => app.schedule_form.error = Some(error.to_owned()),
                }
            }
        });
    });
}

pub fn manage(app: &mut App, ui: &mut egui::Ui, chat: &str) {
    let locale = app.locale;
    let palette = app.palette;
    let pending = app.schedule_pending.is_some();
    heading(
        app,
        ui,
        tr(locale, "Scheduled messages", "Invii programmati"),
    );
    theme::text(
        ui,
        tr(
            locale,
            "Schedules created in this ZapFast. Check your phone if an outcome is uncertain.",
            "Invii creati da questo ZapFast. Se l'esito è incerto, controlla il telefono.",
        ),
        theme::regular(12.5),
        palette.secondary,
    );
    if theme::soft_button(ui, &palette, None, tr(locale, "Refresh", "Aggiorna"), false).clicked() {
        app.actions.push(Action::RefreshSchedules(chat.to_owned()));
    }
    if let Some(error) = &app.schedule_list_error {
        theme::text(ui, error, theme::regular(12.0), palette.secondary);
    }
    let account = app.account().id.clone();
    let connected = app.is_connected();
    let now = crate::util::now();
    // App dereferences to Account; defer mutations until the borrowed rows
    // have been rendered, so no whole-App mutable borrow overlaps them.
    let mut confirmation = app.schedule_cancel_confirm.clone();
    let mut cancel_action = None;
    if let Some(rows) = app.schedule_rows.as_ref() {
        if rows.is_empty() {
            theme::text(
                ui,
                tr(
                    locale,
                    "No scheduled messages here",
                    "Nessun invio programmato",
                ),
                theme::regular(13.5),
                palette.dim,
            );
        }
        // Render a bounded page of variable-height rows without cloning their text.
        const PAGE_SIZE: usize = 40;
        let page_id = ui.make_persistent_id(("native-schedule-page", account.as_str(), chat));
        let pages = rows.len().div_ceil(PAGE_SIZE).max(1);
        let mut page = ui
            .data_mut(|data| data.get_temp::<usize>(page_id).unwrap_or(0))
            .min(pages - 1);
        if pages > 1 {
            ui.horizontal(|ui| {
                if ui
                    .add_enabled(
                        page > 0,
                        egui::Button::new(tr(locale, "Previous", "Precedente")),
                    )
                    .clicked()
                {
                    page -= 1;
                }
                crate::bidi::label(ui, format!("{} / {}", page + 1, pages));
                if ui
                    .add_enabled(
                        page + 1 < pages,
                        egui::Button::new(tr(locale, "Next", "Successiva")),
                    )
                    .clicked()
                {
                    page += 1;
                }
            });
            ui.data_mut(|data| data.insert_temp(page_id, page));
        }
        egui::ScrollArea::vertical()
            .id_salt(("native-schedule-list", page))
            .max_height((ui.ctx().content_rect().height() - 240.0).clamp(100.0, 400.0))
            .show(ui, |ui| {
                for row in rows.iter().skip(page * PAGE_SIZE).take(PAGE_SIZE) {
                    ui.group(|ui| {
                        ui.horizontal_wrapped(|ui| {
                            let day = crate::util::day_key(row.at)
                                .map(|d| d.to_string())
                                .unwrap_or_default();
                            theme::text(
                                ui,
                                format!("{day} · {}", crate::util::clock(row.at)),
                                theme::medium(13.0),
                                palette.text,
                            );
                            theme::text(
                                ui,
                                crate::scheduling::label_at(locale, row.state, row.at, now),
                                theme::regular(12.0),
                                palette.secondary,
                            );
                        });
                        theme::text(ui, &row.text, theme::regular(13.5), palette.text);
                        if row.state.can_cancel() && row.at > now {
                            ui.add_enabled_ui(!pending && connected, |ui| {
                                let confirming =
                                    confirmation.as_deref() == Some(row.key_id.as_str());
                                if confirming {
                                    if theme::pill_button(
                                        ui,
                                        &palette,
                                        tr(locale, "Confirm cancellation", "Conferma annullamento"),
                                        false,
                                    )
                                    .clicked()
                                    {
                                        cancel_action = Some(Action::CancelSchedule {
                                            account: account.clone(),
                                            chat: chat.to_owned(),
                                            key_id: row.key_id.clone(),
                                        });
                                    }
                                    if theme::soft_button(
                                        ui,
                                        &palette,
                                        None,
                                        tr(locale, "Keep message", "Mantieni messaggio"),
                                        false,
                                    )
                                    .clicked()
                                    {
                                        confirmation = None;
                                    }
                                } else if theme::soft_button(
                                    ui,
                                    &palette,
                                    None,
                                    tr(locale, "Cancel send", "Annulla invio"),
                                    false,
                                )
                                .clicked()
                                {
                                    confirmation = Some(row.key_id.clone());
                                }
                            });
                        }
                    });
                }
            });
    } else if app.schedule_list_error.is_none() {
        ui.spinner();
    }
    app.schedule_cancel_confirm = confirmation;
    if let Some(action) = cancel_action {
        app.actions.push(action);
    }
    if theme::soft_button(ui, &palette, None, tr(locale, "Close", "Chiudi"), false).clicked() {
        app.actions.push(Action::CloseDialog);
    }
}
