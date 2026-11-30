//! Older Sunbird icon names that Discord's redesigned drawable set dropped.
use std::{
   collections::HashMap,
   fmt::Write,
   str,
};

pub const PATH: &str = "assets/phoenix_fat_client_aliases.txt";

const FALLBACKS: &[(&str, &str)] = &[
   ("angle_brackets", "embed"),
   ("emoji_smiling_face_with_smiling_eyes", "emoji_slightly_smiling_face"),
   ("image_file_up", "file_up"),
   ("image_spoiler", "spoiler"),
   ("panel_closed", "channel_list"),
   ("panel_open", "window_top"),
   ("paper_lock", "lock"),
   ("puzzle_piece_minus", "circle_minus"),
   ("puzzle_piece_plus", "puzzle_piece"),
   ("puzzle_piece_retry", "retry"),
   ("x_small", "x_small_bold"),
];

pub fn restore(data: &[u8]) -> Option<Vec<u8>> {
   let source = str::from_utf8(data).ok()?;
   let aliases = source
      .lines()
      .filter_map(|line| {
         let (name, target) = line.strip_prefix("drawable ic_mana_")?.split_once(' ')?;
         Some((name, target))
      })
      .collect::<HashMap<_, _>>();
   let mut result = None;
   for &(name, fallback) in FALLBACKS {
      if !aliases.contains_key(name) && let Some(target) = aliases.get(fallback) {
         // Android looks up the backing resource directly and does not follow alias chains.
         let output = result.get_or_insert_with(|| source.trim_end().to_owned());
         let _ = write!(output, "\ndrawable ic_mana_{name} {target}");
      }
   }
   result.map(String::into_bytes)
}

#[cfg(test)]
mod tests {
   use super::*;

   #[test]
   fn falls_back_to_backing_drawables_and_keeps_host_aliases() {
      let input = b"drawable ic_mana_puzzle_piece renamed_puzzle\n\
                    drawable ic_mana_angle_brackets original_console\n\
                    drawable ic_mana_embed renamed_embed\n";
      let expected = b"drawable ic_mana_puzzle_piece renamed_puzzle\n\
                       drawable ic_mana_angle_brackets original_console\n\
                       drawable ic_mana_embed renamed_embed\n\
                       drawable ic_mana_puzzle_piece_plus renamed_puzzle";
      assert_eq!(restore(input).as_deref(), Some(expected.as_slice()));
      assert_eq!(restore(expected), None);
   }
}
