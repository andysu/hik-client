//! Контекстне меню плитки: правий клік по відео (Фаза 8.10).
//!
//! Пункти залежать від режиму (живе відео чи архів) і стану плитки; внизу — ті самі
//! пункти, що в кнопці «Меню» (тема, діагностика, про програму).

use hikview_core::lang::tr;
use hikview_stream::step::Step;

use crate::UiAction;

/// Стан плитки, від якого залежать пункти меню.
#[derive(Debug, Clone, Copy, Default)]
pub struct State {
    pub tile: usize,
    /// Відкрито архів цієї плитки.
    pub archive: bool,
    /// Живе відео: плитку можна розгорнути (кілька плиток або є основний потік).
    pub can_maximize: bool,
    /// Живе відео: плитку зараз розгорнуто.
    pub maximized: bool,
    /// Камера реєстратора: є архів.
    pub has_archive: bool,
    /// Архів: пауза (чи пауза вже запитана).
    pub paused: bool,
    /// Архів: покроковий перегляд доступний зараз.
    pub steps: bool,
    /// Архів: виконується крок — пауза недоступна.
    pub stepping: bool,
    /// Архів через Hik-Connect: без збереження відео.
    pub relay: bool,
    /// Відео вже зберігається.
    pub clip_busy: bool,
    /// Список записів за добу відкрито.
    pub records_open: bool,
}

/// Пункт меню: підпис, клавіша, дія і чи доступний; `None` — розділювач.
#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    pub label: &'static str,
    pub key: &'static str,
    pub action: UiAction,
    pub enabled: bool,
}

/// Пункти для плитки (без загальної частини меню).
pub fn items(s: &State) -> Vec<Option<Item>> {
    let item = |label, key, action, enabled| {
        Some(Item {
            label,
            key,
            action,
            enabled,
        })
    };
    if s.archive {
        vec![
            item(
                if s.paused {
                    tr("Відтворити", "Play")
                } else {
                    tr("Пауза", "Pause")
                },
                tr("пробіл", "Space"),
                UiAction::ArchivePause,
                !s.stepping,
            ),
            item(
                tr("Назад на 10 с", "Back 10 s"),
                "←",
                UiAction::Jump(-10_000),
                true,
            ),
            item(
                tr("Вперед на 10 с", "Forward 10 s"),
                "→",
                UiAction::Jump(10_000),
                true,
            ),
            None,
            item(
                tr("Назад на 1 с, пауза", "Back 1 s, pause"),
                ",",
                UiAction::ArchiveStep(Step::FrameBack),
                s.steps,
            ),
            item(
                tr("Кадр вперед", "Next frame"),
                ".",
                UiAction::ArchiveStep(Step::FrameForward),
                s.steps,
            ),
            item(
                tr("Наступний ключовий кадр", "Next keyframe"),
                "Shift+.",
                UiAction::ArchiveStep(Step::KeyForward),
                s.steps,
            ),
            None,
            item(tr("Стоп-кадр", "Snapshot"), "S", UiAction::Snapshot, true),
            item(
                tr("Зберегти фрагмент відео", "Save video clip"),
                "",
                UiAction::SaveClip,
                !s.relay && !s.clip_busy,
            ),
            item(
                if s.records_open {
                    tr("Сховати записи за добу", "Hide the day’s recordings")
                } else {
                    tr("Записи за добу", "Recordings for the day")
                },
                "L",
                UiAction::ToggleRecords,
                true,
            ),
            item(
                tr("Закрити архів", "Close archive"),
                "Esc",
                UiAction::ExitArchive,
                true,
            ),
        ]
    } else {
        vec![
            item(
                if s.maximized {
                    tr("Повернути сітку", "Back to grid")
                } else {
                    tr("Розгорнути (основний потік)", "Expand (main stream)")
                },
                "Enter",
                UiAction::ToggleMaximize,
                s.can_maximize || s.maximized,
            ),
            item(
                tr("Повний екран", "Full screen"),
                "F11",
                UiAction::Fullscreen,
                true,
            ),
            None,
            item(tr("Стоп-кадр", "Snapshot"), "S", UiAction::Snapshot, true),
            item(
                tr("Архів", "Archive"),
                "A",
                UiAction::Archive(s.tile),
                s.has_archive,
            ),
        ]
    }
}

/// Намалювати меню в точці `pos`. Повертає вибрану дію і чи меню треба закрити
/// (вибрано пункт, клік поза меню або Esc).
pub fn show(
    ctx: &egui::Context,
    pos: egui::Pos2,
    s: &State,
    choice: crate::menu::Choice,
) -> (Option<UiAction>, bool) {
    let mut chosen = None;
    let area = egui::Area::new(egui::Id::unique("tile-context-menu"))
        .order(egui::Order::Foreground)
        .fixed_pos(pos)
        .constrain(true)
        .show(ctx, |ui| {
            egui::Frame::menu(ui.style()).show(ui, |ui| {
                ui.set_min_width(220.0);
                for entry in items(s) {
                    let Some(it) = entry else {
                        ui.separator();
                        continue;
                    };
                    let button = egui::Button::new(it.label).shortcut_text(it.key);
                    if ui.add_enabled(it.enabled, button).clicked() {
                        chosen = Some(it.action);
                    }
                }
                ui.separator();
                if let Some(a) = crate::menu::menu_items(ui, choice) {
                    chosen = Some(UiAction::Menu(a));
                }
            });
        });
    let outside = ctx.input(|i| {
        // Лише лівий клік: правий, що відкрив меню, припадає на його кут і в
        // перший кадр (розмір ще не відомий) міг би закрити меню одразу.
        i.pointer.primary_pressed()
            && i.pointer
                .interact_pos()
                .is_some_and(|p| !area.response.rect.contains(p))
    });
    let esc = ctx.input(|i| i.key_pressed(egui::Key::Escape));
    let close = chosen.is_some() || outside || esc;
    (chosen, close)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn actions(s: &State) -> Vec<UiAction> {
        items(s).into_iter().flatten().map(|i| i.action).collect()
    }

    #[test]
    fn live_menu_has_tile_actions() {
        let s = State {
            tile: 3,
            can_maximize: true,
            has_archive: true,
            ..State::default()
        };
        let a = actions(&s);
        assert!(a.contains(&UiAction::ToggleMaximize));
        assert!(a.contains(&UiAction::Archive(3)));
        assert!(a.contains(&UiAction::Snapshot));
        assert!(!a.contains(&UiAction::ArchivePause));
    }

    #[test]
    fn live_menu_disables_archive_without_channel() {
        let s = State::default();
        let archive = items(&s)
            .into_iter()
            .flatten()
            .find(|i| i.action == UiAction::Archive(0))
            .unwrap();
        assert!(!archive.enabled);
    }

    #[test]
    fn archive_menu_follows_state() {
        let s = State {
            archive: true,
            paused: true,
            steps: false,
            relay: true,
            ..State::default()
        };
        let all: Vec<Item> = items(&s).into_iter().flatten().collect();
        let pause = all
            .iter()
            .find(|i| i.action == UiAction::ArchivePause)
            .unwrap();
        assert_eq!(pause.label, "Відтворити");
        assert!(pause.enabled);
        let step = all
            .iter()
            .find(|i| i.action == UiAction::ArchiveStep(Step::FrameForward))
            .unwrap();
        assert!(!step.enabled);
        let clip = all.iter().find(|i| i.action == UiAction::SaveClip).unwrap();
        assert!(!clip.enabled, "через Hik-Connect відео не зберігається");
        assert!(all.iter().any(|i| i.action == UiAction::ExitArchive));
    }

    #[test]
    fn stepping_blocks_pause() {
        let s = State {
            archive: true,
            stepping: true,
            ..State::default()
        };
        let pause = items(&s)
            .into_iter()
            .flatten()
            .find(|i| i.action == UiAction::ArchivePause)
            .unwrap();
        assert!(!pause.enabled);
    }
}
