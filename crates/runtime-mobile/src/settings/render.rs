//! Builds, rerenders and closes phoenix's pages on the navigator.

use std::collections::{
   HashMap,
   HashSet,
};

use phoenix_runtime::{
   PluginInfo,
   plugin_list::PluginFilter,
};
use phoenix_ui_mobile::{
   Op,
   Prop,
   Props,
   motion,
   prop,
   templates,
};
use phoenix_wire::Value;

use crate::settings::{
   Field,
   Import,
   Job,
   Page,
   PageKind,
   Press,
   Search,
   Settings,
   Show,
   Slot,
   code::{
      code_sections,
      code_spans,
   },
   console::{
      console_sections,
      log_lines,
   },
   pages::{
      install_sections,
      main_sections,
      plugins_sections,
      updater_sections,
   },
   plugin::plugin_sections,
   themes,
   tree::{
      Filter,
      Tree,
      same_shape,
      text,
   },
};

/// Ids Phoenix's captured page layout uses for the parts phoenix fills in.
const PAGE_HEADER_SPACER: u32 = 0x4E1;
const PAGE_CONTENT: u32 = 0x4E4;
const PAGE_HEADER: u32 = 0x562;
const PAGE_BACK: u32 = 0x565;
const PAGE_TITLE: u32 = 0x56A;

/// Filter in place so the focused native input and its selection survive edits.
/// Each catalog source has its own empty row, which terminates its group.
/// `kept` gains the plugins `show` keeps, and those already in it show too.
fn filter_cards(
   trees: &mut [Tree],
   query: &str,
   show: Show,
   plugins: &[PluginInfo],
   kept: &mut HashSet<Box<str>>,
) -> Vec<Op> {
   let mut found = false;
   let mut ops = Vec::new();
   for tree in trees {
      let hidden = match &tree.filter {
         Some(Filter::Card(name, description)) => {
            // The default filter also handles themes, which have no plugin state.
            let visible = show == Show::Plugins(PluginFilter::All)
               || kept.contains(name)
               || (show.keeps(plugins.iter().find(|plugin| plugin.name == name.as_ref()))
                  && kept.insert(name.clone()));
            let matched = visible
               && phoenix_runtime::plugin_list::matches_query(name, Some(description), query);
            found |= matched;
            !matched
         },
         Some(Filter::Empty) => std::mem::take(&mut found),
         None => continue,
      };
      let key = prop!("hidden");
      let value = Value::Bool(hidden);
      if phoenix_ui_mobile::get_prop(&tree.props, key) != Some(&value) {
         tree.set(key, Some(value.clone()));
         if tree.id != 0 {
            ops.push(Op::Update {
               id:    tree.id,
               props: vec![(key, value)],
            });
         }
      }
   }
   ops
}

fn forced_text(seq: i64, value: &str) -> (Prop, Value) {
   let end = i32::try_from(value.encode_utf16().count()).unwrap_or(i32::MAX);
   (
      prop!("forceValue"),
      Value::Obj(vec![
         (prop!("seq").key(), Value::I64(seq)),
         (prop!("text").key(), text(value)),
         (prop!("start").key(), Value::I32(end)),
         (prop!("end").key(), Value::I32(end)),
      ]),
   )
}

impl Settings {
   pub fn page_index(&self) -> usize {
      self.screen.as_ref().map_or(0, |screen| {
         (screen.rust_pages().map_or(0, <[i32]>::len) + screen.stack.len()).saturating_sub(1)
      })
   }

   /// The filter picked on `page`.
   pub fn filter(&self, page: Search) -> Show {
      self
         .filters
         .get(&page)
         .copied()
         .unwrap_or(Show::Plugins(PluginFilter::All))
   }

   pub fn build(&mut self, tree: &mut Tree, inherited: Option<Press>, ops: &mut Vec<Op>) -> i32 {
      let press = tree.press.or(inherited);
      let kids = tree
         .kids
         .iter_mut()
         .map(|kid| self.build(kid, press, ops))
         .collect::<Vec<i32>>();
      tree.id = self.next_id;
      self.next_id += 1;
      if let Some(press) = press {
         self.handlers.insert(tree.id, press);
      }
      let mut props = tree.props.clone();
      // Only restore a search on mount. Echoing every edit can move the
      // cursor or overwrite a newer composition still in the keyboard.
      if let Some(Slot::Input(field @ Field::Search(_))) = tree.slot
         && let Some(query) = self.drafts.get(&field).filter(|text| !text.is_empty())
      {
         self.force_seq += 1;
         props.push(forced_text(self.force_seq, query));
      }
      let motion = tree.animate.as_ref().map(|animate| {
         let (first, reused) = self.slots.take(tree.id, animate.worklet.slot_count());
         let bound = animate.worklet.bind(first);
         props.push(bound.prop());
         let start = if animate.flipped {
            &animate.other
         } else {
            &tree.props
         };
         let mut commands = bound.rest(start);
         if reused {
            commands.extend(bound.pin(start, animate.spring));
         }
         if animate.flipped {
            commands.extend(bound.spring(start, &tree.props, animate.spring));
         }
         commands
      });
      ops.push(Op::Create {
         id: tree.id,
         kind: tree.kind.clone(),
         props,
      });
      if let Some(commands) = motion {
         self.motion.extend(motion::words(&commands));
      }
      if !kids.is_empty() {
         ops.push(Op::Children {
            id:  tree.id,
            ids: kids,
         });
      }
      tree.id
   }

   pub fn forget(&mut self, ids: &[i32]) {
      for id in ids {
         self.handlers.remove(id);
         self.slots.release(*id);
         self.log_rows.remove(id);
      }
   }

   fn navigator_ops(&self) -> Vec<Op> {
      let Some(screen) = &self.screen else {
         return Vec::new();
      };
      let Some(navigator) = screen.navigator_id() else {
         return Vec::new();
      };
      let mut ids = screen.rust_pages().unwrap_or_default().to_vec();
      ids.extend(screen.stack.iter().map(|page| page.root));
      vec![Op::Children { id: navigator, ids }, Op::Update {
         id:    navigator,
         props: vec![(
            Prop::INDEX,
            Value::I32(i32::try_from(self.page_index()).unwrap_or(i32::MAX)),
         )],
      }]
   }

   fn slots(&self) -> impl Iterator<Item = (i32, Slot)> + '_ {
      self
         .screen
         .iter()
         .flat_map(|screen| &screen.stack)
         .flat_map(|page| page.slots.iter().cloned())
   }

   pub fn slot(&self, node: i32) -> Option<Slot> {
      self
         .slots()
         .find_map(|(id, slot)| (id == node).then_some(slot))
   }

   /// Fills every open console's log box with the current lines.
   // ponytail: rebuilds all lines per refresh (refreshes coalesce through
   // LOG_QUEUED); prepend only the new lines if this ever shows up in a trace.
   fn log_ops(&mut self) -> Vec<Op> {
      let boxes = self
         .slots()
         .filter(|(_, slot)| *slot == Slot::Log)
         .map(|(id, _)| id)
         .collect::<Vec<i32>>();
      let mut ops = Vec::new();
      for log_box in boxes {
         let mut lines = log_lines();
         let ids = lines
            .iter_mut()
            .map(|line| self.build(line, None, &mut ops))
            .collect::<Vec<i32>>();
         let old = self
            .log_rows
            .insert(log_box, ids.clone())
            .unwrap_or_default();
         if let Some(page) = self.screen.as_mut().and_then(|screen| {
            screen
               .stack
               .iter_mut()
               .find(|page| page.slots.contains(&(log_box, Slot::Log)))
         }) {
            page.ids.retain(|id| !old.contains(id));
            page.ids.extend(&ids);
         }
         ops.push(Op::Children { id: log_box, ids });
         if !old.is_empty() {
            self.forget(&old);
            ops.push(Op::Delete { ids: old });
         }
      }
      ops
   }

   /// Empties the inputs that hold `field`. `forceValue` rather than `value`,
   /// which the host ignores while the keyboard has edits in flight.
   fn clear_ops(&mut self, field: Field) -> Vec<Op> {
      let inputs = self
         .slots()
         .filter(|(_, slot)| *slot == Slot::Input(field))
         .map(|(id, _)| id)
         .collect::<Vec<i32>>();
      inputs
         .into_iter()
         .map(|id| {
            self.force_seq += 1;
            Op::Update {
               id,
               props: vec![forced_text(self.force_seq, "")],
            }
         })
         .collect()
   }

   #[expect(clippy::too_many_lines, reason = "one arm per job")]
   pub fn run(&mut self, job: Job) -> Vec<Op> {
      match job {
         Job::Draft(field, draft) => {
            let ops = match field {
               Field::Search(page) => {
                  let show = self.filter(page);
                  let kept = self.kept.entry(page).or_default();
                  if self.drafts.get(&field).map_or("", String::as_str) != draft {
                     kept.clear();
                  }
                  self
                     .screen
                     .iter_mut()
                     .flat_map(|screen| &mut screen.stack)
                     .filter(|page| {
                        page
                           .slots
                           .iter()
                           .any(|(_, slot)| *slot == Slot::Input(field))
                     })
                     .flat_map(|page| {
                        filter_cards(&mut page.trees, &draft, show, &self.plugins, kept)
                     })
                     .collect()
               },
               Field::Code(_) => {
                  self
                     .slots()
                     .filter(|(_, slot)| *slot == Slot::Input(field))
                     .map(|(id, _)| {
                        Op::Update {
                           id,
                           props: vec![(prop!("valueSpans"), code_spans(&draft))],
                        }
                     })
                     .collect()
               },
               _ => Vec::new(),
            };
            self.drafts.insert(field, draft);
            ops
         },
         Job::Filter(page, index) => {
            let Some(&show) = Show::choices(page).get(index) else {
               return Vec::new();
            };
            self.filters.insert(page, show);
            self.kept.remove(&page);
            self.rerender_all(None)
         },
         Job::Log => self.log_ops(),
         #[cfg(target_os = "android")]
         Job::Press(Press::ToggleDeveloperMode) => {
            self.rerender_all(Some(Press::ToggleDeveloperMode))
         },
         #[cfg(target_os = "android")]
         Job::Press(Press::InstallDiscord(_) | Press::Submit(Field::DiscordVersion)) => Vec::new(),
         Job::ThemeChanged => self.theme_changed(),
         Job::Press(Press::Submit(Field::Eval)) => {
            let mut ops = self.log_ops();
            ops.extend(self.clear_ops(Field::Eval));
            ops
         },
         Job::Haptic(_)
         | Job::Press(
            Press::Submit(Field::Search(_) | Field::Code(_))
            | Press::PickFile
            | Press::OpenSelect(..)
            | Press::OpenFilter(_)
            | Press::ExportList
            | Press::ImportList
            | Press::PickTheme
            | Press::PickIcon
            | Press::PickAppIcon
            | Press::RestoreAppIcon
            | Press::OpenSite
            | Press::Measure
            | Press::CheckUpdates
            | Press::PluginEntry(_),
         ) => Vec::new(),
         Job::Refresh
         | Job::Press(
            Press::Submit(Field::Repository | Field::Setting(..) | Field::ThemeParam(..))
            | Press::SaveCode(_)
            | Press::Reload(_)
            | Press::ApplyUpdate
            | Press::Listed(_)
            | Press::RepoListed(..)
            | Press::RemoveRepo(_)
            | Press::RefetchRepos
            | Press::StartDiscordUpdate
            | Press::LoginServer(_)
            | Press::RemoveServer(_)
            | Press::ThemeParam(..),
         )
         | Job::Picked(_)
         | Job::PickedTheme(_)
         | Job::PickedIcon(_)
         | Job::Chosen(..) => self.rerender_all(None),
         Job::Press(
            Press::Submit(field @ (Field::Install | Field::ThemeUrl | Field::IconUrl | Field::Server)),
         ) => {
            let mut ops = self.clear_ops(field);
            ops.extend(self.rerender_all(None));
            ops
         },
         Job::Press(Press::OpenIconPack(index)) => self.open_page(PageKind::IconPack(index)),
         Job::Press(Press::OpenThemes) => {
            self.theme_status = None;
            self.open_page(PageKind::Themes)
         },
         Job::Press(Press::OpenServers) => self.open_page(PageKind::Servers),
         Job::Press(Press::OpenMain) => self.open_page(PageKind::Main),
         Job::Press(Press::OpenPlugins) => {
            self.kept.remove(&Search::Plugins);
            self.open_page(PageKind::Plugins)
         },
         Job::Press(Press::OpenImport(page)) => self.open_page(PageKind::Import(page)),
         Job::Press(Press::OpenUpdater) => self.open_page(PageKind::Updater),
         Job::Press(Press::OpenConsole) => {
            let mut ops = self.open_page(PageKind::Console);
            ops.extend(self.log_ops());
            ops
         },
         Job::Press(Press::OpenPlugin(index)) => self.open_page(PageKind::Plugin(index)),
         Job::Press(Press::OpenTheme(index)) => self.open_page(PageKind::Theme(index)),
         Job::Press(Press::OpenInstall) => {
            self.install_status = None;
            self.kept.remove(&Search::Catalog);
            self.open_page(PageKind::Install)
         },
         Job::Press(Press::EditCode(index)) => self.open_page(PageKind::Code(index)),
         Job::Press(Press::OpenDiscordUpdate) => self.open_page(PageKind::DiscordUpdate),
         Job::Press(
            press @ (Press::Toggle(_)
            | Press::Setting(..)
            | Press::Choose(..)
            | Press::ToggleExpandComposer
            | Press::ToggleStaff
            | Press::ToggleRemoteShell
            | Press::ToggleChannel
            | Press::ServerActivity(_)
            | Press::ServerTweak(_)
            | Press::ToggleTheme(_)
            | Press::SelectIconPack(_)),
         ) => self.rerender_all(Some(press)),
         #[cfg(target_os = "android")]
         Job::Press(press @ Press::Notify(_)) => self.rerender_all(Some(press)),
         Job::Radius(file, slider, percent) => self.radius_ops(&file, slider, percent),
         Job::Press(Press::Back) => self.close_top(),
         Job::Press(Press::Uninstall(_) | Press::DeleteTheme(_) | Press::DeleteIconPack(_)) => {
            let mut ops = self.close_top();
            ops.extend(self.rerender_all(None));
            ops
         },
         Job::NavigateTo(index) => {
            let mut ops = Vec::new();
            while self
               .screen
               .as_ref()
               .is_some_and(|screen| !screen.stack.is_empty())
               && self.page_index() > index
            {
               ops.extend(self.close_top());
            }
            ops
         },
      }
   }

   fn radius_ops(&mut self, file: &str, slider: i32, percent: Option<u16>) -> Vec<Op> {
      let mut ops = Vec::new();
      if let Some(screen) = &mut self.screen {
         for page in &mut screen.stack {
            if matches!(page.kind, PageKind::Theme(_)) {
               themes::update_radius(&mut page.trees, file, slider, percent, &mut ops);
            }
         }
      }
      ops
   }

   fn render(&self, kind: PageKind) -> (String, Vec<Tree>) {
      match kind {
         PageKind::Main => ("General".to_owned(), main_sections(&self.plugins)),
         PageKind::Plugins => {
            (
               "Plugins".to_owned(),
               plugins_sections(&self.plugins, self.filter(Search::Plugins)),
            )
         },
         PageKind::Import(page) => {
            let status = match page {
               Import::Theme => &self.theme_status,
               Import::Icons => &None,
               Import::Plugin | Import::Repositories => &self.install_status,
            };
            (page.title().to_owned(), page.sections(status.as_ref()))
         },
         PageKind::Updater => ("Updater".to_owned(), updater_sections()),
         PageKind::Console => ("Console".to_owned(), console_sections()),
         PageKind::Install => {
            (
               "Plugin Catalog".to_owned(),
               install_sections(
                  self.install_status.as_ref(),
                  &self.plugins,
                  &self.installing,
                  self.filter(Search::Catalog),
               ),
            )
         },
         PageKind::Code(index) => {
            let source = self.drafts.get(&Field::Code(index)).map(String::as_str);
            let name = self
               .plugins
               .get(index)
               .map_or("plugin", |plugin| plugin.name.as_str());
            ("Edit code".to_owned(), code_sections(index, name, source))
         },
         PageKind::Plugin(index) => {
            self.plugins.get(index).map_or_else(
               || ("Plugin".to_owned(), Vec::new()),
               |plugin| (plugin.name.clone(), plugin_sections(index, plugin)),
            )
         },
         PageKind::IconPack(index) => themes::icon_pack_page(index),
         PageKind::Themes => {
            (
               "Themes".to_owned(),
               themes::sections(self.theme_status.as_ref()),
            )
         },
         PageKind::Theme(index) => themes::theme_page(index),
         PageKind::Servers => {
            (
               "Servers".to_owned(),
               super::servers::sections(self.server_status.as_ref(), self.removing.as_deref()),
            )
         },
         PageKind::DiscordUpdate => {
            #[cfg(target_os = "android")]
            let sections = super::updater::sections();
            #[cfg(not(target_os = "android"))]
            let sections = Vec::new();
            ("Discord update".to_owned(), sections)
         },
      }
   }

   /// Rebuilds every open page. The switches `flipped` targets spring from
   /// their old state.
   fn rerender_all(&mut self, flipped: Option<Press>) -> Vec<Op> {
      let kinds = self.screen.as_ref().map_or_default(|screen| {
         screen
            .stack
            .iter()
            .map(|page| page.kind)
            .collect::<Vec<PageKind>>()
      });
      let mut ops = Vec::new();
      for (position, kind) in kinds.into_iter().enumerate() {
         // Rebuilding these would drop what is being typed into them.
         if matches!(kind, PageKind::Console | PageKind::Code(_)) {
            continue;
         }
         let (_, mut sections) = self.render(kind);
         self.apply_drafts(kind, &mut sections);
         // Same layout: update the changed nodes and spring the flipped switch,
         // so the other rows are not rebuilt (and do not flicker).
         let old = self
            .screen
            .as_mut()
            .and_then(|screen| screen.stack.get_mut(position))
            .map_or_default(|page| std::mem::take(&mut page.trees));
         // Keep the matching prefix mounted. A catalog response or a new
         // install can change the results below a focused input.
         let mut kept = 0;
         for (before, after) in old.iter().zip(&mut sections) {
            if !same_shape(before, after) {
               break;
            }
            self.patch(before, after, &mut ops);
            kept += 1;
         }
         let changed = kept != old.len() || kept != sections.len();
         for section in &mut sections[kept..] {
            if let Some(press) = flipped {
               section.flip(press, false);
            }
            self.build(section, None, &mut ops);
         }
         let Some(page) = self
            .screen
            .as_mut()
            .and_then(|screen| screen.stack.get_mut(position))
         else {
            continue;
         };
         page.trees = sections;
         if changed {
            page.slots = page.trees.iter().flat_map(Tree::slots).collect();
            let removed = old[kept..].iter().flat_map(Tree::ids).collect::<Vec<_>>();
            page.ids.retain(|id| !removed.contains(id));
            page
               .ids
               .extend(page.trees[kept..].iter().flat_map(Tree::ids));
            ops.push(Op::Children {
               id:  page.content,
               ids: page.trees.iter().map(|tree| tree.id).collect(),
            });
            if !removed.is_empty() {
               self.forget(&removed);
               ops.push(Op::Delete { ids: removed });
            }
         }
      }
      ops
   }

   /// Gives `new` the ids of `old` (same shape) and sends what changed.
   fn patch(&mut self, old: &Tree, new: &mut Tree, ops: &mut Vec<Op>) {
      new.id = old.id;
      if let Some(animate) = &new.animate {
         // The motion worklet only updates visual channels.
         if let Some(checked) = phoenix_ui_mobile::get_prop(&new.props, Prop::ACCESSIBILITY_CHECKED)
            && Some(checked) != phoenix_ui_mobile::get_prop(&old.props, Prop::ACCESSIBILITY_CHECKED)
         {
            ops.push(Op::Update {
               id:    old.id,
               props: vec![(Prop::ACCESSIBILITY_CHECKED, checked.clone())],
            });
         }
         if old.props != new.props
            && let Some(&(first, _)) = self.slots.owned.get(&old.id)
         {
            let commands =
               animate
                  .worklet
                  .bind(first)
                  .spring(&old.props, &new.props, animate.spring);
            self.motion.extend(motion::words(&commands));
         }
      } else {
         let changed = new
            .props
            .iter()
            .filter(|(key, value)| !old.props.iter().any(|(k, v)| k == key && v == value))
            .cloned()
            .collect::<Props>();
         if !changed.is_empty() {
            ops.push(Op::Update {
               id:    old.id,
               props: changed,
            });
         }
      }
      for (old, new) in old.kids.iter().zip(&mut new.kids) {
         self.patch(old, new, ops);
      }
   }

   /// Restores unsubmitted text when a page with inputs is rebuilt.
   fn apply_drafts(&mut self, kind: PageKind, trees: &mut [Tree]) {
      fn apply(tree: &mut Tree, drafts: &HashMap<Field, String>) {
         if let Some(Slot::Input(field)) = tree.slot
            && let Some(draft) = drafts.get(&field)
         {
            if matches!(field, Field::Search(_)) {
               return;
            }
            tree.set(Prop::VALUE, Some(text(draft)));
            if matches!(field, Field::Code(_)) {
               tree.set(prop!("valueSpans"), Some(code_spans(draft)));
            }
         }
         for kid in &mut tree.kids {
            apply(kid, drafts);
         }
      }

      let search = match kind {
         PageKind::Plugins => Some(Search::Plugins),
         PageKind::Install => Some(Search::Catalog),
         PageKind::Themes => Some(Search::Themes),
         _ => None,
      };
      if let Some(field) = search {
         let show = self.filter(field);
         filter_cards(
            trees,
            self
               .drafts
               .get(&Field::Search(field))
               .map_or("", String::as_str),
            show,
            &self.plugins,
            self.kept.entry(field).or_default(),
         );
      }
      for tree in trees {
         apply(tree, &self.drafts);
      }
   }

   fn open_page(&mut self, kind: PageKind) -> Vec<Op> {
      let Some(screen) = &self.screen else {
         return Vec::new();
      };
      if screen.stack.last().is_some_and(|page| page.kind == kind) {
         return Vec::new();
      }
      if screen.rust_pages().is_none() {
         log::warn!("settings: no navigator pages known yet");
         return Vec::new();
      }
      let header = screen.header.clone();
      let (title, mut sections) = self.render(kind);
      self.apply_drafts(kind, &mut sections);
      let title = title.as_str();

      let mut page = Tree::from_template(&templates().page);
      page.set(Prop::PANE_TITLE, Some(text(title)));
      if let Some(title_node) = page.find(PAGE_TITLE) {
         title_node.set(Prop::TEXT, Some(text(title)));
      }
      if let Some(header) = header {
         let value = |key: Prop| {
            header
               .iter()
               .find(|(existing, _)| *existing == key)
               .map(|(_, value)| value.clone())
         };
         let height = value(Prop::HEIGHT);
         if let Some(node) = page.find(PAGE_HEADER) {
            for key in [Prop::PADDING, Prop::HEIGHT] {
               if let Some(found) = value(key) {
                  node.set(key, Some(found));
               }
            }
         }
         if let (Some(node), Some(height)) = (page.find(PAGE_HEADER_SPACER), height) {
            node.set(Prop::HEIGHT, Some(height));
         }
      }
      if let Some(back) = page.find(PAGE_BACK) {
         back.set(Prop::ACCESSIBILITY_LABEL, Some(text("Back")));
         back.press = Some(Press::Back);
      }
      if let Some(content) = page.find(PAGE_CONTENT) {
         content.kids = sections;
      }

      let mut ops = Vec::new();
      let root = self.build(&mut page, None, &mut ops);
      let ids = page.ids();
      let slots = page.slots();
      let Some(content) = page.find(PAGE_CONTENT) else {
         log::warn!("settings: the page layout has no content node");
         return Vec::new();
      };
      let trees = std::mem::take(&mut content.kids);
      let content = content.id;
      if let Some(screen) = &mut self.screen {
         screen.stack.push(Page {
            root,
            ids,
            kind,
            content,
            slots,
            trees,
         });
      }
      ops.extend(self.navigator_ops());
      ops
   }

   /// Rebuilds the injected row and open pages after Phoenix redraws Settings
   /// in another theme.
   fn theme_changed(&mut self) -> Vec<Op> {
      let mut ops = self.replace_entry();
      let Some(screen) = &mut self.screen else {
         return ops;
      };
      // Closing the last page here would offer a pending restart while the
      // user is still editing the theme.
      let pages = std::mem::take(&mut screen.stack);
      let console_open = pages.iter().any(|page| page.kind == PageKind::Console);
      for page in &pages {
         self.forget(&page.ids);
      }
      for page in pages {
         ops.extend(self.open_page(page.kind));
         ops.push(Op::Delete { ids: page.ids });
      }
      if console_open {
         ops.extend(self.log_ops());
      }
      ops
   }

   fn replace_entry(&mut self) -> Vec<Op> {
      let Some((list, mut ids, search, old)) = self.screen.as_ref().and_then(|screen| {
         let rows = screen.rows.as_ref()?;
         Some((
            screen.list,
            rows.rust.clone(),
            rows.search,
            rows.entry.ids.clone(),
         ))
      }) else {
         return Vec::new();
      };
      let (entry, mut ops) = self.entry_ops();
      let at = usize::from(search.is_some() && ids.first() == search.as_ref());
      ids.insert(at, entry.root);
      if let Some(rows) = self.screen.as_mut().and_then(|screen| screen.rows.as_mut()) {
         rows.entry = entry;
      }
      ops.push(Op::Children { id: list, ids });
      self.forget(&old);
      ops.push(Op::Delete { ids: old });
      ops
   }

   fn close_top(&mut self) -> Vec<Op> {
      let Some(page) = self.screen.as_mut().and_then(|screen| screen.stack.pop()) else {
         return Vec::new();
      };
      if self
         .screen
         .as_ref()
         .is_some_and(|screen| screen.stack.is_empty())
      {
         phoenix_runtime::offer_pending_restart();
      }
      self.forget(&page.ids);
      let mut ops = self.navigator_ops();
      ops.push(Op::Delete { ids: page.ids });
      ops
   }
}

#[cfg(test)]
mod tests {
   use std::sync::MutexGuard;

   use phoenix_runtime::{
      Header,
      PluginState,
      repos,
      update::Listed,
   };
   use phoenix_ui_mobile::get_prop;

   use super::*;
   use crate::settings::{
      Navigator,
      Screen,
      pages::catalog_cards,
      rows::switch_row,
      settings,
   };

   const ENABLED: usize = 1;
   const DISABLED: usize = 2;

   fn plugin(name: &str, state: PluginState) -> PluginInfo {
      PluginInfo {
         name: name.to_owned(),
         state,
         installed: true,
         header: Header::default(),
         settings: Vec::new(),
         permissions: Vec::new(),
      }
   }

   fn on_and_off() -> Vec<PluginInfo> {
      vec![
         plugin("call-timer", PluginState::On),
         plugin("hide-media", PluginState::Off),
         plugin("read-all", PluginState::On),
      ]
   }

   /// The Plugins page just opened, in the one state there is, so tests take
   /// turns.
   fn opened(plugins: Vec<PluginInfo>) -> MutexGuard<'static, Settings> {
      let mut state = settings();
      state.screen = Some(Screen {
         list:      1,
         rows:      None,
         navigator: Some(Navigator {
            id:         2,
            rust_pages: Some(vec![3]),
         }),
         header:    None,
         stack:     Vec::new(),
      });
      state.plugins = plugins;
      state.filters.clear();
      state.kept.clear();
      state.drafts.clear();
      state.run(Job::Press(Press::OpenPlugins));
      state
   }

   fn page(state: &Settings) -> &[Tree] {
      &state.screen.as_ref().expect("open").stack[0].trees
   }

   fn search(state: &mut Settings, query: &str) {
      state.run(Job::Draft(Field::Search(Search::Plugins), query.to_owned()));
   }

   /// Switches a plugin as a press on its card does.
   fn switch(state: &mut Settings, at: usize, to: PluginState) {
      state.plugins[at].state = to;
      state.run(Job::Press(Press::Toggle(at)));
   }

   fn label(tree: &Tree) -> &str {
      match get_prop(&tree.props, Prop::ACCESSIBILITY_LABEL) {
         Some(Value::Str(label)) => label,
         _ => panic!("no label"),
      }
   }

   /// The cards and empty rows that show, in order.
   fn showing(trees: &[Tree]) -> Vec<&str> {
      trees
         .iter()
         .filter(|tree| get_prop(&tree.props, prop!("hidden")) != Some(&Value::Bool(true)))
         .filter_map(|tree| {
            match tree.filter.as_ref()? {
               Filter::Card(name, _) => Some(&**name),
               Filter::Empty => Some(label(&tree.kids[0].kids[0])),
            }
         })
         .collect()
   }

   #[test]
   fn the_plugins_page_shows_what_its_filter_keeps() {
      let mut state = opened(on_and_off());
      assert_eq!(showing(page(&state)), [
         "call-timer",
         "hide-media",
         "read-all"
      ]);
      let row = |state: &Settings| label(&page(state)[1].kids[0].kids[0]).to_owned();
      assert_eq!(row(&state), "Filter plugins, Show All");

      state.run(Job::Filter(Search::Plugins, ENABLED));
      assert_eq!(showing(page(&state)), ["call-timer", "read-all"]);
      assert_eq!(row(&state), "Filter plugins, Show Enabled");

      state.run(Job::Filter(Search::Plugins, DISABLED));
      assert_eq!(showing(page(&state)), ["hide-media"]);
      search(&mut state, "a");
      assert_eq!(showing(page(&state)), ["hide-media"]);
      state.run(Job::Filter(Search::Plugins, ENABLED));
      assert_eq!(showing(page(&state)), ["call-timer", "read-all"]);
      search(&mut state, "read");
      assert_eq!(showing(page(&state)), ["read-all"]);
      search(&mut state, "media");
      assert_eq!(showing(page(&state)), ["No plugins found"]);
      search(&mut state, "");
      assert_eq!(showing(page(&state)), ["call-timer", "read-all"]);
   }

   #[test]
   fn a_plugin_switched_off_stays_until_the_list_is_asked_for_again() {
      let again: [fn(&mut Settings); 3] = [
         |state| {
            state.run(Job::Filter(Search::Plugins, ENABLED));
         },
         |state| search(state, "a"),
         |state| {
            state.run(Job::Press(Press::Back));
            state.run(Job::Press(Press::OpenPlugins));
         },
      ];
      for ask in again {
         let mut state = opened(on_and_off());
         state.run(Job::Filter(Search::Plugins, ENABLED));
         switch(&mut state, 0, PluginState::Off);
         assert_eq!(showing(page(&state)), ["call-timer", "read-all"]);
         state.run(Job::Refresh);
         state.run(Job::ThemeChanged);
         assert_eq!(showing(page(&state)), ["call-timer", "read-all"]);
         ask(&mut state);
         assert_eq!(showing(page(&state)), ["read-all"]);
      }
   }

   #[test]
   fn the_empty_row_says_what_is_empty() {
      let mut state = opened(vec![plugin("call-timer", PluginState::On)]);
      state.run(Job::Filter(Search::Plugins, DISABLED));
      assert_eq!(showing(page(&state)), ["No disabled plugins"]);
      state.run(Job::Filter(Search::Plugins, ENABLED));
      switch(&mut state, 0, PluginState::Off);
      assert_eq!(showing(page(&state)), ["call-timer"]);
      search(&mut state, "call");
      assert_eq!(showing(page(&state)), ["No enabled plugins"]);
   }

   #[test]
   fn the_catalog_filters_every_source_by_the_installed_copy() {
      let listed = |names: &[&str]| {
         names
            .iter()
            .map(|name| {
               Listed {
                  name:        (*name).to_owned(),
                  version:     None,
                  description: String::new(),
                  warning:     None,
                  platform:    phoenix_runtime::PluginPlatform::default(),
                  format:      phoenix_runtime::update::Format::Js,
                  repo:        None,
                  download:    None,
               }
            })
            .collect::<Vec<_>>()
      };
      let site = listed(&["call-timer", "hide-media", "translate"]);
      let repo = listed(&["read-all"]);
      let plugins = on_and_off();
      let shown = |at: usize, query: &str| {
         let show = Show::choices(Search::Catalog)[at];
         let sources = repos::Sources::new();
         let mut trees = catalog_cards(&site, &plugins, &[], show, &sources, None);
         trees.extend(catalog_cards(&repo, &plugins, &[], show, &sources, Some(0)));
         filter_cards(&mut trees, query, show, &plugins, &mut HashSet::new());
         showing(&trees).join(", ")
      };
      assert_eq!(shown(0, ""), "call-timer, hide-media, translate, read-all");
      assert_eq!(shown(1, ""), "translate, Every listed plugin is installed");
      assert_eq!(shown(2, ""), "call-timer, read-all");
      assert_eq!(shown(3, ""), "hide-media, No disabled plugins");
      assert_eq!(shown(2, "read"), "No plugins found, read-all");
   }

   #[test]
   fn the_catalog_has_the_filter_under_its_search_box() {
      let show = Show::NotInstalled;
      let page = install_sections(None, &[], &[], show);
      let row = &page[2].kids[0].kids[0];
      assert_eq!(label(row), "Filter plugins, Not Installed");
      assert_eq!(row.press, Some(Press::OpenFilter(Search::Catalog)));
   }

   #[test]
   fn a_pressed_switch_shows_while_no_motion_is_known() {
      let row = |on| switch_row(None, "Title", None, on, Press::OpenConsole, None);
      for on in [true, false] {
         let (old, mut new) = (row(!on), row(on));
         assert!(same_shape(&old, &new));
         let mut state = settings();
         let mut ops = Vec::new();
         state.patch(&old, &mut new, &mut ops);
         assert!(state.motion.is_empty());
         let changed = ops
            .iter()
            .map(|op| {
               let Op::Update { props, .. } = op else {
                  panic!("{op:?}");
               };
               props.iter().map(|&(key, _)| key).collect()
            })
            .collect::<Vec<Vec<Prop>>>();
         // The row's state, the track's colors and the knob's place.
         assert_eq!(changed, [
            vec![Prop::ACCESSIBILITY_CHECKED],
            vec![prop!("background"), prop!("borderColor")],
            vec![prop!("translateX")],
         ]);
      }
   }
}
