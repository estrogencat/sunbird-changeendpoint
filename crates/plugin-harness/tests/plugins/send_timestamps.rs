use std::time::{
   SystemTime,
   UNIX_EPOCH,
};

use plugin_harness::scenario;

fn timestamp(token: &str) -> u64 {
   token
      .strip_prefix("<t:")
      .and_then(|rest| rest.strip_suffix(":t>"))
      .and_then(|seconds| seconds.parse().ok())
      .unwrap_or_else(|| panic!("invalid timestamp {token:?}"))
}

scenario!(stamps_the_next_time_of_day, |app| {
   let sent = app.send("meet at `13:37`").expect("the message is sent");

   let at = timestamp(sent.strip_prefix("meet at ").unwrap());
   let now = SystemTime::now()
      .duration_since(UNIX_EPOCH)
      .expect("the clock is past 1970")
      .as_secs();
   assert!(
      (now..=now + 86_400).contains(&at),
      "{at} is not within a day of {now}"
   );
});

scenario!(leaves_other_code_alone, |app| {
   for text in [
      "run `cargo build`",
      "``a `b ```13:37` x```",
      "`dangling ```a `13:37` y```",
      "```\n`13:37`\n````",
      "```13:37```",
      "``at `13:37` sharp``",
      "```\nlog `a` `13:37`\n```",
   ] {
      assert_eq!(app.send(text).as_deref(), Some(text));
   }
});

scenario!(stamps_a_time_after_a_code_block, |app| {
   for before in [
      "```log``` at ",
      "```\n`13:37`\n``` at ",
      "``a `13:37` b`` at ",
      "```log```",
   ] {
      let sent = app
         .send(&format!("{before}`13:37` today"))
         .expect("the message is sent");
      let token = sent
         .strip_prefix(before)
         .unwrap()
         .strip_suffix(" today")
         .unwrap();
      assert!(timestamp(token) > 0);
   }
});
