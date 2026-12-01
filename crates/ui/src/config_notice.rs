//! The notice shown when the saved configuration couldn't be loaded.
//!
//! Nothing is saved while it is up, so the file on disk is never overwritten before the
//! user knows about it.

use std::path::Path;

use gpui_kit::component::{Sizable, alert::Alert, button::Button, h_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::app::AgnoPeriphApp;
use crate::game_profiles::ConfigLoadError;

impl AgnoPeriphApp {
    /// Why the saved configuration couldn't be loaded, while saving is on hold for it.
    pub fn config_load_error(&self) -> Option<&ConfigLoadError> {
        self.config_error.as_ref()
    }

    /// Saves the current settings over a damaged file that has a backup.
    fn replace_damaged_config(&mut self, cx: &mut Context<Self>) {
        if !self
            .config_error
            .as_ref()
            .is_some_and(ConfigLoadError::has_backup)
        {
            return;
        }
        self.config_error = None;
        self.save_config();
        cx.notify();
    }
}

/// Title and message for the notice.
fn describe(error: &ConfigLoadError) -> (&'static str, String) {
    const DAMAGED: &str = "Your settings file is damaged";
    const REOPEN: &str = "quit AgnoPeriph from the notification area and open it again";

    match error {
        ConfigLoadError::Unreadable { path, reason } => (
            "Couldn’t open your settings file",
            format!(
                "AgnoPeriph started with default settings and won’t save changes, because it couldn’t read {}: {reason}. Close anything using the file, then {REOPEN}.",
                path.display()
            ),
        ),
        ConfigLoadError::Damaged {
            path,
            reason,
            backup: Ok(backup),
        } => (
            DAMAGED,
            format!(
                "AgnoPeriph started with default settings and won’t save changes until you replace {} ({reason}). A copy of it is saved as {}. To repair it instead, edit the file, then {REOPEN}.",
                path.display(),
                file_name(backup)
            ),
        ),
        ConfigLoadError::Damaged {
            path,
            reason,
            backup: Err(backup_error),
        } => (
            DAMAGED,
            format!(
                "AgnoPeriph started with default settings and won’t save changes, because it couldn’t copy {} ({reason}): {backup_error}. Repair or move the file, then {REOPEN}.",
                path.display()
            ),
        ),
    }
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
}

pub(crate) fn render(
    app: &AgnoPeriphApp,
    cx: &mut Context<AgnoPeriphApp>,
) -> Option<impl IntoElement + use<>> {
    let error = app.config_load_error()?;
    let (title, message) = describe(error);
    Some(
        h_flex()
            .gap_3()
            .items_start()
            .child(
                Alert::warning("config-notice", message)
                    .title(title)
                    .flex_1()
                    .min_w_0(),
            )
            .when(error.has_backup(), |this| {
                this.child(
                    Button::new("config-replace")
                        .outline()
                        .small()
                        .label("Replace settings file")
                        .on_click(cx.listener(|this, _, _, cx| this.replace_damaged_config(cx))),
                )
            }),
    )
}
