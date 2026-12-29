//! "Report this device": copies the diagnostic report and opens the project's issue page, so
//! that owners of hardware the maintainers lack can say what works. Nothing is sent by the app.

use gpui_kit::component::{
    ActiveTheme, WindowExt,
    button::{Button, ButtonVariants},
    dialog::{DialogAction, DialogClose, DialogFooter},
    v_flex,
};
use gpui_kit::*;

use crate::app::AgnoPeriphApp;

/// The issue template chooser. It has no query, because `explorer.exe` can misread one.
pub const REPORT_PAGE: &str = "https://github.com/D9theCoder/AgnoPeriph/issues/new/choose";

impl AgnoPeriphApp {
    /// Explains what a report holds before anything leaves the app.
    pub(crate) fn open_device_report(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(device) = self.selected_raw() else {
            return;
        };
        let title = format!("Report {}", device.info.model_name);
        let app = cx.entity().downgrade();
        window.open_dialog(cx, move |dialog, _, cx| {
            let muted = cx.theme().muted_foreground;
            let app = app.clone();
            dialog
                .title(title.clone())
                .w(px(460.))
                .child(
                    v_flex()
                        .id("device-report")
                        .gap_3()
                        .text_sm()
                        .child(
                            "Your report tells the developers what works on this device and what does not.",
                        )
                        .child(
                            "AgnoPeriph copies the report to the clipboard and opens GitHub in your browser. Paste the report into the new issue.",
                        )
                        .child(div().text_color(muted).child(
                            "The report lists your connected devices, their settings and recent USB data. Issues are public, so read the report before you post it.",
                        )),
                )
                .footer(
                    DialogFooter::new()
                        .gap_2()
                        .child(
                            DialogClose::new()
                                .child(Button::new("report-cancel").outline().label("Cancel")),
                        )
                        .child(
                            DialogAction::new().child(
                                Button::new("report-confirm")
                                    .primary()
                                    .label("Copy and open GitHub")
                                    .on_click(move |_, window, cx| {
                                        let _ = app.update(cx, |this, cx| {
                                            this.copy_diagnostics(window, cx);
                                            this.open_report_page(cx);
                                        });
                                    }),
                            ),
                        ),
                )
        });
    }

    fn open_report_page(&mut self, cx: &mut Context<Self>) {
        if let Err(err) = self.system.open_url(REPORT_PAGE) {
            self.show_banner(
                "Couldn’t open GitHub",
                format!("{err}. The report is on the clipboard."),
            );
            cx.notify();
        }
    }
}
