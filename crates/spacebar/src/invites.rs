//! Invite links of Spacebar's own sites.
//!
//! Phoenix only knows Discord's invite addresses. A link to one of these sites
//! becomes one that reads the same and leads to `discord.gg`, which Phoenix
//! opens itself and asks the account's server about. It turns back when the
//! message is sent or edited.

const HOSTS: [&str; 3] = ["sbar.fyi", "sbar.top", "fermi.chat"];
const PATHS: [&str; 2] = ["/invite/", "/i/"];
const DISCORD: &str = "https://discord.gg/";

const fn in_code(byte: u8) -> bool {
   byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_')
}

/// The host, path and code of the invite `link` starts with.
fn invite(link: &str) -> Option<(&str, &str)> {
   let host = link.split('/').next()?;
   let known = HOSTS.iter().any(|own| {
      host.strip_suffix(own).is_some_and(|sub| sub.is_empty() || sub.ends_with('.'))
   });
   let path = &link[host.len()..];
   let start = PATHS.iter().find(|start| path.starts_with(**start))?;
   let code = &path[start.len()..];
   let code = &code[..code.bytes().position(|byte| !in_code(byte)).unwrap_or(code.len())];
   (known && !code.is_empty()).then(|| (&link[..host.len() + start.len() + code.len()], code))
}

/// `text` with links to these sites as ones Phoenix opens, or `None` without
/// any.
#[must_use]
pub fn shown(text: &str) -> Option<String> {
   if !text.contains("://") || text.contains('`') {
      return None;
   }
   let mut out = String::with_capacity(text.len());
   let mut rest = text;
   let mut changed = false;
   while let Some(at) = rest.find("://") {
      let start = ["https", "http"]
         .into_iter()
         .find(|scheme| rest[..at].ends_with(scheme))
         .map(|scheme| at - scheme.len());
      let (link, after) = (&rest[at + 3..], at + 3);
      // Links that are set apart already stay.
      let plain = start.is_some_and(|start| !rest[..start].ends_with(['(', '<']));
      if let Some(((shown, code), start)) = invite(link).filter(|_| plain).zip(start) {
         out.extend([&rest[..start], "[", shown, "](", DISCORD, code, ")"]);
         rest = &link[shown.len()..];
         changed = true;
      } else {
         out.push_str(&rest[..after]);
         rest = link;
      }
   }
   out.push_str(rest);
   changed.then_some(out)
}

/// `text` with what [`shown`] made turned back, or `None` without any.
#[must_use]
pub fn typed(text: &str) -> Option<String> {
   let mut out = String::with_capacity(text.len());
   let mut rest = text;
   let mut changed = false;
   while let Some(at) = rest.find('[') {
      let link = &rest[at + 1..];
      let whole = invite(link).and_then(|(shown, code)| {
         let end = format!("]({DISCORD}{code})");
         link[shown.len()..].starts_with(&end).then_some((shown, end.len()))
      });
      if let Some((shown, end)) = whole {
         out.push_str(&rest[..at]);
         out.push_str("https://");
         out.push_str(shown);
         rest = &link[shown.len() + end..];
         changed = true;
      } else {
         out.push_str(&rest[..=at]);
         rest = link;
      }
   }
   out.push_str(rest);
   changed.then_some(out)
}

#[cfg(test)]
mod tests {
   use super::{
      shown,
      typed,
   };

   #[test]
   fn links_invites_both_ways() {
      let text = "hi https://sbar.fyi/invite/aB-1, or https://web.fermi.chat/i/x_2?y https://discord.gg/z";
      let out = shown(text).unwrap();
      assert_eq!(
         out,
         "hi [sbar.fyi/invite/aB-1](https://discord.gg/aB-1), or \
          [web.fermi.chat/i/x_2](https://discord.gg/x_2)?y https://discord.gg/z"
      );
      assert_eq!(typed(&out).as_deref(), Some(text));
   }

   #[test]
   fn leaves_everything_else() {
      for text in [
         "no links [at all](x)",
         "https://sbar.fyi/",
         "https://sbar.fyi/invite/",
         "https://notsbar.fyi/invite/a",
         "https://example.test/invite/a",
         "<https://sbar.fyi/invite/a>",
         "[a](https://sbar.fyi/invite/a)",
         "`https://sbar.fyi/invite/a`",
         "ftp://sbar.fyi/invite/a",
      ] {
         assert_eq!(shown(text), None, "{text}");
         assert_eq!(typed(text), None, "{text}");
      }
      assert_eq!(typed("[sbar.fyi/i/a](https://discord.gg/b)"), None);
   }
}
