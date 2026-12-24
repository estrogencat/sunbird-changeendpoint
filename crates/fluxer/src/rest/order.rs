//! Moved channels.
//!
//! Phoenix names the new positions of all channels that changed place, counted
//! apart for categories and the channels in each. Fluxer moves one channel at
//! a time to behind another one, so the order Phoenix shows is worked out and
//! every channel that isn't in its place yet is moved there.

use std::collections::{BTreeMap, HashMap, HashSet};

use serde_json::{Value, json};

use crate::json::{id_at, items};

const CATEGORY: u64 = 4;
/// Voice and stage channels, which come after all others.
const VOICE: [u64; 2] = [2, 13];

#[derive(Clone, Copy, PartialEq, Eq)]
struct Place {
   id:       u64,
   kind:     u64,
   position: i64,
   parent:   Option<u64>,
}

impl Place {
   /// Channels that Phoenix sorts among each other.
   const fn group(&self) -> (Option<u64>, bool) {
      (self.parent, self.kind == CATEGORY)
   }

   /// Where Phoenix shows it within its group.
   fn rank(&self) -> (bool, i64, u64) {
      (VOICE.contains(&self.kind), self.position, self.id)
   }
}

fn position(value: &Value) -> Option<i64> {
   let found = value.get("position")?;
   found.as_i64().or_else(|| found.as_str()?.parse().ok())
}

fn place(id: u64, channel: &Value) -> Place {
   Place {
      id,
      kind: id_at(channel, "type").unwrap_or(0),
      position: position(channel).unwrap_or(0),
      parent: id_at(channel, "parent_id"),
   }
}

/// The ids of each group in the order Phoenix shows.
fn shown(places: &[Place]) -> BTreeMap<(Option<u64>, bool), Vec<u64>> {
   let mut sorted = places.to_vec();
   sorted.sort_by_key(Place::rank);
   let mut out: BTreeMap<_, Vec<u64>> = BTreeMap::new();
   for place in sorted {
      out.entry(place.group()).or_default().push(place.id);
   }
   out
}

/// Where `ids` can stay, the most of them that are already in order. `now` has
/// the place of each one that is there.
fn staying(ids: &[u64], now: &HashMap<u64, usize>) -> HashSet<u64> {
   // for each one the longest run that ends with it, and the one before
   let mut runs: Vec<(usize, Option<usize>)> = Vec::with_capacity(ids.len());
   for (at, id) in ids.iter().enumerate() {
      let best = now.get(id).and_then(|here| {
         (0..at)
            .filter(|&before| runs[before].0 > 0 && now.get(&ids[before]).is_some_and(|there| there < here))
            .max_by_key(|&before| runs[before].0)
      });
      let length = if now.contains_key(id) { best.map_or(1, |before| runs[before].0 + 1) } else { 0 };
      runs.push((length, best));
   }
   let mut at = (0..ids.len()).filter(|&at| runs[at].0 > 0).max_by_key(|&at| runs[at].0);
   let mut out = HashSet::new();
   while let Some(here) = at {
      out.insert(ids[here]);
      at = runs[here].1;
   }
   out
}

/// Everything outside of a category. Fluxer lets channels sit between
/// categories, which Phoenix doesn't show, so they keep their turns.
fn top(before: &[u64], categories: &[u64], loose: &[u64], is_category: impl Fn(u64) -> bool) -> Vec<u64> {
   let mut categories = categories.iter().copied();
   let mut left = loose.iter().copied();
   let stayed = before.iter().filter(|&&id| !is_category(id)).count();
   // channels that came out of a category go behind the last loose one
   let last = before.iter().rposition(|&id| !is_category(id));
   let extra = loose.len().saturating_sub(stayed);
   let mut out = Vec::new();
   if last.is_none() {
      out.extend(left.by_ref());
   }
   for (at, &id) in before.iter().enumerate() {
      if is_category(id) {
         out.extend(categories.next());
      } else {
         out.extend(left.next());
         if last == Some(at) {
            out.extend(left.by_ref().take(extra));
         }
      }
   }
   out.extend(left);
   out.extend(categories);
   out
}

/// The moves for Fluxer that do what Phoenix's `moves` ask for. `channels` are
/// Fluxer's current ones.
pub fn moves(moves: &Value, channels: &HashMap<u64, Value>) -> Vec<Value> {
   let before: Vec<Place> = channels.iter().map(|(&id, channel)| place(id, channel)).collect();
   let mut after = before.clone();
   let mut locked = HashSet::new();
   for change in moves.as_array().into_iter().flatten() {
      let Some(place) = id_at(change, "id").and_then(|id| after.iter_mut().find(|place| place.id == id)) else {
         continue;
      };
      if let Some(position) = position(change) {
         place.position = position;
      }
      if change.get("parent_id").is_some() && place.kind != CATEGORY {
         place.parent = id_at(change, "parent_id");
      }
      if change.get("lock_permissions").and_then(Value::as_bool) == Some(true) {
         locked.insert(place.id);
      }
   }
   let (old, new) = (shown(&before), shown(&after));
   let is_category = |id: u64| before.iter().any(|place| place.id == id && place.kind == CATEGORY);
   let mut parents: Vec<Option<u64>> = new.keys().map(|(parent, _)| *parent).collect();
   parents.dedup();
   let mut out = Vec::new();
   for parent in parents {
      let same = |category| old.get(&(parent, category)) == new.get(&(parent, category));
      if same(false) && same(true) {
         continue;
      }
      let mut now: Vec<Place> = before.iter().filter(|place| place.parent == parent).copied().collect();
      now.sort_by_key(|place| (place.position, place.id));
      let now: Vec<u64> = now.into_iter().map(|place| place.id).collect();
      let group = |category| {
         let key = (parent, category);
         // one that looks the same stays the way Fluxer has it
         if same(category) {
            now.iter().copied().filter(|&id| is_category(id) == category).collect()
         } else {
            new.get(&key).cloned().unwrap_or_default()
         }
      };
      let wanted = if parent.is_none() { top(&now, &group(true), &group(false), is_category) } else { group(false) };
      let places = now.iter().enumerate().map(|(at, &id)| (id, at)).collect();
      let staying = staying(&wanted, &places);
      let mut last = None;
      for id in wanted {
         if !staying.contains(&id) {
            let mut change = json!({
               "id": id.to_string(),
               "parent_id": parent.map(|parent| parent.to_string()),
               "preceding_sibling_id": last.map(|last: u64| last.to_string()),
            });
            if locked.contains(&id) {
               change["lock_permissions"] = json!(true);
            }
            out.push(change);
         }
         last = Some(id);
      }
   }
   out
}

/// `roles` in the order that Phoenix's `moves` ask for, with their new
/// positions, for the answer Fluxer doesn't give.
pub fn roles(moves: &Value, roles: &HashMap<u64, Value>) -> Vec<Value> {
   let wrapped = json!({ "moves": moves });
   let wanted: HashMap<u64, i64> =
      items(&wrapped, "moves").filter_map(|change| Some((id_at(change, "id")?, position(change)?))).collect();
   let mut out: Vec<(i64, u64, Value)> = roles
      .iter()
      .map(|(&id, role)| {
         let at = wanted.get(&id).copied().or_else(|| position(role)).unwrap_or(0);
         let mut role = role.clone();
         if role.is_object() {
            role["position"] = json!(at);
         }
         (at, id, role)
      })
      .collect();
   out.sort_by_key(|(at, id, _)| (*at, *id));
   out.into_iter().map(|(.., role)| role).collect()
}

#[cfg(test)]
mod tests {
   use std::collections::HashMap;

   use serde_json::{Value, json};

   use super::{moves, roles};

   /// `(id, type, parent)` in Fluxer's order, 0 for no parent.
   fn server(list: &[(u64, u64, u64)]) -> HashMap<u64, Value> {
      list
         .iter()
         .zip(1..)
         .map(|(&(id, kind, parent), at)| {
            let parent = (parent != 0).then(|| parent.to_string());
            (id, json!({ "id": id.to_string(), "type": kind, "position": at, "parent_id": parent }))
         })
         .collect()
   }

   /// What each parent holds after Fluxer did `moves` one by one.
   fn done(channels: &HashMap<u64, Value>, moves: &[Value], parent: u64) -> Vec<u64> {
      let number = |value: &Value| value.as_str().map_or(0, |id| id.parse::<u64>().unwrap());
      let mut all: Vec<(u64, u64)> = channels.iter().map(|(&id, held)| (id, number(&held["parent_id"]))).collect();
      all.sort_by_key(|(id, _)| channels[id]["position"].as_i64());
      for change in moves {
         let id = number(&change["id"]);
         all.retain(|(held, _)| *held != id);
         let behind = number(&change["preceding_sibling_id"]);
         let at = if behind == 0 { 0 } else { all.iter().position(|(held, _)| *held == behind).unwrap() + 1 };
         all.insert(at, (id, number(&change["parent_id"])));
      }
      all.into_iter().filter(|(_, held)| *held == parent).map(|(id, _)| id).collect()
   }

   fn at(list: &[(u64, i64)]) -> Value {
      list.iter().map(|(id, position)| json!({ "id": id.to_string(), "position": position })).collect()
   }

   #[test]
   fn moves_within_a_category() {
      let channels = server(&[(1, 4, 0), (2, 0, 1), (3, 0, 1), (4, 0, 1), (5, 2, 1)]);
      let out = moves(&at(&[(3, 0), (4, 1), (2, 2)]), &channels);
      assert_eq!(out, [json!({ "id": "2", "parent_id": "1", "preceding_sibling_id": "4" })]);
      assert_eq!(done(&channels, &out, 1), [3, 4, 2, 5]);
      assert_eq!(moves(&at(&[(2, 0), (3, 1), (4, 2)]), &channels).len(), 0);
   }

   #[test]
   fn keeps_voice_below() {
      let channels = server(&[(1, 4, 0), (2, 0, 1), (5, 2, 1), (6, 13, 1), (7, 4, 0), (8, 0, 7)]);
      // Discord counts voice channels apart, so their positions overlap
      let out = moves(&at(&[(6, 0), (5, 1)]), &channels);
      assert_eq!(done(&channels, &out, 1), [2, 6, 5]);
      let over = json!([{ "id": "8", "position": 9, "parent_id": "1", "lock_permissions": true }]);
      let out = moves(&over, &channels);
      assert_eq!(out, [json!({ "id": "8", "parent_id": "1", "preceding_sibling_id": "2", "lock_permissions": true })]);
      assert_eq!(done(&channels, &out, 1), [2, 8, 5, 6]);
   }

   #[test]
   fn moves_categories() {
      let channels = server(&[(9, 0, 0), (1, 4, 0), (2, 0, 1), (3, 4, 0), (4, 0, 3), (5, 4, 0)]);
      let out = moves(&at(&[(5, 0), (1, 1), (3, 2)]), &channels);
      assert_eq!(out, [json!({ "id": "5", "parent_id": null, "preceding_sibling_id": "9" })]);
      assert_eq!(done(&channels, &out, 0), [9, 5, 1, 3]);
   }

   #[test]
   fn leaves_loose_channels_between_categories() {
      let channels = server(&[(1, 4, 0), (9, 0, 0), (3, 4, 0), (4, 0, 3)]);
      let out = moves(&at(&[(3, 0), (1, 1)]), &channels);
      assert_eq!(done(&channels, &out, 0), [3, 9, 1]);
      let out = moves(&json!([{ "id": "4", "position": 9, "parent_id": null }]), &channels);
      assert_eq!(done(&channels, &out, 0), [1, 9, 4, 3]);
      let none_loose = server(&[(1, 4, 0), (2, 0, 1)]);
      let out = moves(&json!([{ "id": "2", "parent_id": null }]), &none_loose);
      assert_eq!(done(&none_loose, &out, 0), [2, 1]);
   }

   #[test]
   fn turns_a_whole_list_around() {
      let channels = server(&[(1, 0, 0), (2, 0, 0), (3, 0, 0), (4, 0, 0), (5, 0, 0)]);
      let out = moves(&at(&[(5, 0), (3, 1), (4, 2), (1, 3), (2, 4)]), &channels);
      assert_eq!((out.len(), done(&channels, &out, 0)), (3, vec![5, 3, 4, 1, 2]));
   }

   #[test]
   fn ignores_what_it_cannot_use() {
      let channels = server(&[(1, 0, 0), (2, 0, 0)]);
      for odd in [json!(null), json!({}), json!([{ "id": "99", "position": 0 }, { "position": 1 }, 4])] {
         assert_eq!(moves(&odd, &channels).len(), 0);
      }
   }

   #[test]
   fn lists_roles_in_their_new_order() {
      let held = HashMap::from([(1, json!({ "id": "1", "position": 0 })), (2, json!({ "id": "2", "position": 1 })), (3, json!({ "id": "3", "position": 2 }))]);
      let out = roles(&at(&[(2, 2), (3, 1)]), &held);
      let ids: Vec<&Value> = out.iter().map(|role| &role["id"]).collect();
      assert_eq!((json!(ids), &out[2]["position"]), (json!(["1", "3", "2"]), &json!(2)));
   }
}
