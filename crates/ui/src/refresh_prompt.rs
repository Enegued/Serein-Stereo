//! One-time offer of the steady refresh rate on a G-SYNC display, shown over the app.
use crate::{
	MessagingUi, dialog,
	i18n::{translate, translate_args},
};

impl MessagingUi {
	/// Offers the steady refresh rate once the app is up, when the desktop found a G-SYNC
	/// display. Either answer is kept, so the question is asked once per device.
	pub(super) fn show_steady_refresh_prompt(&mut self, ctx: &egui::Context) {
		// Turning the setting on by hand answers the question as well.
		self.steady_refresh_prompted |= self.steady_refresh_rate;
		if !self.gsync_detected || self.steady_refresh_prompted {
			return;
		}
		let choice = dialog::Confirm::new(
			"steady-refresh-prompt",
			translate("steady-refresh-prompt-title"),
			"steady-refresh-prompt-body",
		)
		.confirm_label("steady-refresh-prompt-turn-on")
		.cancel_label("steady-refresh-prompt-keep-off")
		.note(
			dialog::Level::Info,
			translate_args(
				"steady-refresh-prompt-settings",
				&[
					("page", &translate("page-general")),
					("group", &translate("general-graphics")),
				],
			),
		)
		.show(ctx);
		if let Some(choice) = choice {
			self.steady_refresh_rate = choice == dialog::Choice::Confirmed;
			self.steady_refresh_prompted = true;
		}
	}
}

#[cfg(test)]
mod tests {
	use super::*;

	#[test]
	fn steady_refresh_offer_survives_a_session_end() {
		// Logging out or switching accounts before answering must not drop the offer.
		let mut ui = MessagingUi {
			gsync_detected: true,
			..Default::default()
		};
		ui.clear();
		assert!(ui.gsync_detected);
	}
}
