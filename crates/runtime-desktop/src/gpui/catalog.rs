//! The Plugin Catalog tab: the site's plugins with their install buttons.

use std::collections::HashSet;

use phoenix_runtime::update::{
   self,
   Catalog,
   Listed,
};

use super::{
   Action,
   BtnSize,
   BtnVariant,
   Builder,
   CatalogGroup,
   DesktopCompat,
   RawDiv,
   UiState,
   matches_query,
};

/// The filters, then the site's plugins as a grid of cards, each with its
/// install button.
pub(super) fn render_tab(
   b: &Builder,
   root: RawDiv,
   installed: &HashSet<String>,
   ui: &UiState,
   search: Option<crate::modal::PageField>,
) -> RawDiv {
   const GROUPS: [Option<CatalogGroup>; 4] = [
      None,
      Some(CatalogGroup::Desktop),
      Some(CatalogGroup::Partial),
      Some(CatalogGroup::Other),
   ];
   let dropdown = super::page::Dropdown {
      label:   CatalogGroup::label(ui.catalog_filter),
      open:    ui.catalog_filter_open,
      toggle:  Action::ToggleCatalogFilterMenu,
      options: GROUPS
         .into_iter()
         .map(|group| {
            (
               CatalogGroup::label(group),
               group == ui.catalog_filter,
               Action::SetCatalogFilter(group),
            )
         })
         .collect(),
   };
   let refresh = b.push_button(
      b.h_row(6.0, false),
      "sunbird-catalog-refresh",
      "Refresh",
      BtnVariant::Secondary,
      BtnSize::Small,
      Action::RefreshCatalog,
   );
   let (root, query) = super::page::toolbar(b, root, search, &dropdown, refresh);

   let catalog = update::catalog();
   if matches!(catalog, Catalog::Unfetched) {
      update::fetch_catalog();
   }
   let items = match catalog {
      Catalog::Unfetched | Catalog::Loading => {
         let mut message = b.card(8.0, 14.0, 8.0, 0.18);
         message = b.push_div(
            message,
            b.text_block(
               "Fetching catalog...",
               "Loading official plugins from assets.sunbird.tools.",
            ),
         );
         return b.push_div(root, message);
      },
      Catalog::Failed(err) => {
         let mut message = b.card(8.0, 14.0, 8.0, 0.22);
         message = b.push_div(
            message,
            b.action_row(
               "sunbird-catalog-retry",
               "Could not reach catalog",
               &err,
               "Retry",
               BtnVariant::Primary,
               BtnSize::Small,
               Action::RefreshCatalog,
            ),
         );
         return b.push_div(root, message);
      },
      Catalog::Loaded(items) => items,
   };

   let cards = items
      .iter()
      .filter(|item| {
         ui.catalog_filter
            .is_none_or(|group| CatalogGroup::of(item) == group)
            && matches_query(&item.name, Some(&item.description), &query)
      })
      .map(|item| item_card(b, item, installed.contains(&item.name)))
      .collect();
   b.push_div(
      root,
      super::plugins::grid(
         b,
         "Plugin Catalog",
         cards,
         "No plugins match the current filters.",
      ),
   )
}

/// A site plugin's card: its name, description and note, and its install
/// button over its desktop support.
fn item_card(b: &Builder, item: &Listed, installed: bool) -> RawDiv {
   let mut desc = item.description.clone();
   if let Some(note) = item.warning.as_deref().filter(|note| !note.is_empty()) {
      desc.push_str(" · Note: ");
      desc.push_str(note);
   }

   let badge = b.compat_badge(DesktopCompat::of(&item.name, &item.platform));
   let text = super::plugins::card_text(b, &item.name, &desc, badge);

   let variant = if installed {
      BtnVariant::Secondary
   } else {
      BtnVariant::Primary
   };
   // Nothing this platform cannot run offers an install.
   let mut controls = b.h_row(8.0, false);
   if item.platform.supported() {
      controls = b.push_button(
         controls,
         &format!("sunbird-cat-{}", item.name),
         if installed { "Reinstall" } else { "Install" },
         variant,
         BtnSize::Small,
         Action::InstallCatalog(item.name.clone()),
      );
   }
   super::plugins::frame(b, text, controls)
}
