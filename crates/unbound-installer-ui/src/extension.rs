use unbound_app::{AppContext, AppEvent, DirtyFlags, EventOutcome, ViewBuilder};

use crate::i18n::Locale;
use crate::view_model::{WizardPage, WizardViewModel};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CustomPageSpec {
    pub id: String,
    pub title: String,
    pub insert_after: WizardPage,
}

impl CustomPageSpec {
    #[must_use]
    pub fn new(id: impl Into<String>, title: impl Into<String>, insert_after: WizardPage) -> Self {
        Self {
            id: id.into(),
            title: title.into(),
            insert_after,
        }
    }
}

pub trait WizardExtension: Send + Sync {
    fn custom_pages(&self) -> Vec<CustomPageSpec> {
        Vec::new()
    }

    fn render_builtin_page(
        &self,
        page: WizardPage,
        vm: &WizardViewModel,
        lang: Locale,
        ui: &mut ViewBuilder<'_>,
    ) -> bool {
        let _ = (page, vm, lang, ui);
        false
    }

    fn render_custom_page(
        &self,
        page_id: &str,
        vm: &WizardViewModel,
        lang: Locale,
        ui: &mut ViewBuilder<'_>,
    ) {
        let _ = (page_id, vm, lang, ui);
    }

    fn on_event(
        &self,
        event: &AppEvent,
        vm: &mut WizardViewModel,
        ctx: &mut AppContext,
    ) -> EventOutcome {
        let _ = (event, vm, ctx);
        EventOutcome::new(DirtyFlags::NONE)
    }

    fn can_go_next(&self, page_id: &str, vm: &WizardViewModel) -> bool {
        let _ = (page_id, vm);
        true
    }
}
