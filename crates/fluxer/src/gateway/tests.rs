use std::sync::{Arc, Mutex};

use serde_json::{Value, json};

use super::{Link, NO_SESSION, PAUSE, opened};
use crate::{
   favorites::{self, Reading},
   state::{Account, account},
};

const RELAY: &str = "ws://127.0.0.1:1/g";

fn guild(id: &str, count: u64, channels: &[&str]) -> Value {
   json!({
      "id": id, "member_count": count, "joined_at": "2026-01-01T00:00:00.000Z",
      "properties": { "id": id, "name": "ten", "owner_id": "2" },
      "roles": [{ "id": id, "name": "@everyone", "permissions": "1024" }],
      "channels": channels.iter().map(|channel| json!({
         "id": channel, "type": 0, "name": "general", "last_message_id": "5", "permission_overwrites": [],
      })).collect::<Vec<_>>(),
      "members": [{ "user": { "id": "1" }, "roles": [], "joined_at": "2026-01-01T00:00:00.000Z" }],
      "emojis": [], "stickers": [], "presences": [], "voice_states": [],
   })
}

fn ready(session: &str) -> Value {
   json!({
      "version": 1, "session_id": session,
      "user": { "id": "1", "username": "me" },
      "users": [{ "id": "2", "username": "two", "discriminator": "0002" }],
      "relationships": [{ "id": "2", "type": 3, "nickname": "deux" }],
      "private_channels": [
         { "id": "20", "type": 1, "last_message_id": null, "recipients": [{ "id": "2", "username": "two" }] },
         { "id": "1", "type": 999 },
      ],
      "guilds": [guild("10", 3, &["11", "12"]), guild("30", 900, &["31"])],
      "user_settings": { "status": "online" },
   })
}

fn link() -> Link {
   Link::new(Arc::new(Account::new(1)), RELAY)
}

fn signed_in() -> Link {
   let link = link();
   link.up(br#"{"op":2,"d":{"token":"flx_x","properties":{}}}"#);
   assert_eq!(event(&link, "READY", 1, &ready("abc")).len(), 2);
   link
}

fn read(frames: &[Vec<u8>]) -> Vec<Value> {
   frames.iter().map(|frame| serde_json::from_slice(frame).unwrap()).collect()
}

fn up(link: &Link, op: u64, data: &Value) -> Vec<Value> {
   read(&link.up(json!({ "op": op, "d": data }).to_string().as_bytes()))
}

fn event(link: &Link, name: &str, seq: u64, data: &Value) -> Vec<Value> {
   read(&link.down(json!({ "op": 0, "t": name, "s": seq, "d": data }).to_string().as_bytes()))
}

fn names(frames: &[Value]) -> Vec<&str> {
   frames.iter().map(|frame| frame["t"].as_str().unwrap()).collect()
}

#[test]
fn identify_is_small_and_plain() {
   let link = link();
   let huge = "x".repeat(20_000);
   let sent = up(&link, 2, &json!({
      "token": "flx_x", "capabilities": 1_767_421, "compress": false,
      "properties": { "os": "Windows", "browser": "Discord Client", "client_build_number": 1, "extra": huge },
      "presence": { "status": "unknown", "since": 0, "activities": [], "afk": false },
      "client_state": { "guild_versions": {}, "initial_guild_id": "10" },
   }));
   assert_eq!(sent, [json!({ "op": 2, "d": {
      "token": "flx_x", "flags": 52, "initial_guild_id": "10",
      "properties": { "os": "Windows", "browser": "Sunbird", "device": "" },
   } })]);
   let sent = up(&link, 2, &json!({ "token": "flx_x", "properties": null, "client_state": { "initial_guild_id": null } }));
   assert_eq!(sent[0]["d"]["properties"], json!({ "os": "", "browser": "Sunbird", "device": "" }));
   assert!(sent[0]["d"].get("presence").is_none() && sent[0]["d"].get("initial_guild_id").is_none());
}

#[test]
fn only_known_ops_go_up() {
   let link = signed_in();
   for op in [5, 13, 16, 18, 19, 20, 22, 34, 36, 41, 99] {
      assert_eq!(up(&link, op, &json!({ "channel_id": "11" })).len(), 0, "{op}");
   }
   assert_eq!(up(&link, 1, &json!(7)), [json!({ "op": 1, "d": 7 })]);
   assert_eq!(up(&link, 1, &json!(null)), [json!({ "op": 1, "d": null })]);
   assert_eq!(up(&link, 40, &json!({ "seq": 9, "qos": {} })), [json!({ "op": 1, "d": 9 })]);
   assert_eq!(link.up(b"not json").len(), 0);
   assert_eq!(link.up(b"[]").len(), 0);
}

#[test]
fn nothing_but_a_start_goes_first() {
   let link = link();
   assert_eq!(up(&link, 3, &json!({ "status": "online" })).len(), 0);
   assert_eq!(up(&link, 37, &json!({ "subscriptions": { "10": { "typing": true } } })).len(), 0);
   let sent = up(&link, 6, &json!({ "token": "flx_x", "session_id": "nope", "seq": null, "extra": 1 }));
   assert_eq!(sent, [json!({ "op": 6, "d": { "token": "flx_x", "session_id": "nope", "seq": 0 } })]);
}

#[test]
fn the_same_status_goes_once() {
   let link = signed_in();
   let status = json!({ "status": "idle", "since": 5, "activities": [], "afk": true });
   assert_eq!(up(&link, 3, &status).len(), 1);
   assert_eq!(up(&link, 3, &status).len(), 0);
}

#[test]
fn asks_for_members_in_parts() {
   let link = signed_in();
   let users: Vec<String> = (1000..1250).map(|id| id.to_string()).collect();
   let sent = up(&link, 8, &json!({ "guild_id": ["10"], "user_ids": users, "query": null, "nonce": "n", "presences": true }));
   assert_eq!(sent.len(), 3);
   assert_eq!(sent[2]["d"]["user_ids"].as_array().unwrap().len(), 50);
   assert_eq!((&sent[0]["d"]["guild_id"], &sent[0]["d"]["nonce"]), (&json!("10"), &json!("n")));
   assert!(sent[0]["d"].get("query").is_none());
   let sent = up(&link, 8, &json!({ "guild_id": ["10", "30"], "query": "a", "limit": 500 }));
   assert_eq!(sent, [json!({ "op": 8, "d": { "guild_ids": ["10", "30"], "query": "a", "limit": 100 } })]);
   assert_eq!(up(&link, 8, &json!({ "guild_id": "10", "user_ids": "2" }))[0]["d"]["user_ids"], json!(["2"]));
   assert_eq!(up(&link, 8, &json!({ "guild_id": "10", "user_ids": [] })).len(), 0);
   assert_eq!(up(&link, 8, &json!({ "query": "a" })).len(), 0);
}

#[test]
fn control_frames_pass() {
   let link = link();
   for frame in [r#"{"d":{"heartbeat_interval":41250},"op":10}"#, r#"{"d":null,"op":1}"#, r#"{"op":11}"#, r#"{"op":7}"#] {
      assert_eq!(link.down(frame.as_bytes()), [frame.as_bytes()]);
   }
   assert_eq!(link.down(br#"{"d":false,"op":9}"#), [NO_SESSION]);
   assert_eq!(link.down(br#"{"d":{"code":1,"message":"x"},"op":12}"#).len(), 0);
   assert_eq!(link.down(b"{").len(), 0);
}

#[test]
fn ready_comes_in_two() {
   let link = link();
   link.up(br#"{"op":2,"d":{"token":"flx_x"}}"#);
   let frame = json!({ "op": 0, "t": "READY", "s": 1, "d": ready("two") }).to_string();
   let sent = link.down(frame.as_bytes());
   assert!(sent[0].starts_with(br#"{"t":"READY","s":1,"op":0,"d":{"#));
   assert!(sent[1].starts_with(br#"{"t":"READY_SUPPLEMENTAL","s":1,"op":0,"d":{"#));
   let sent = read(&sent);
   assert_eq!(sent[0]["d"]["resume_gateway_url"], RELAY);
   assert_eq!(sent[0]["d"]["private_channels"].as_array().unwrap().len(), 1);
}

/// A thread as Fluxer's events hold it.
fn thread(id: &str) -> Value {
   json!({
      "id": id, "type": 11, "guild_id": "10", "parent_id": "11", "owner_id": "2", "name": "a thread", "flags": 0,
      "last_message_id": null, "last_pin_timestamp": null, "rate_limit_per_user": 0, "message_count": 0,
      "total_message_sent": 0, "member_count": 1, "thread_metadata": {
         "archived": false, "locked": false, "auto_archive_duration": 4320,
         "archive_timestamp": "2026-01-01T00:00:00.000Z", "create_timestamp": "2026-01-01T00:00:00.000Z",
      },
   })
}

#[test]
fn threads_come_and_go() {
   let link = signed_in();
   let held = |thread: u64| link.shared.account.state().channel(thread).cloned();
   let mut mine = thread("50");
   mine["newly_created"] = json!(true);
   mine["member"] = json!({ "id": "50", "user_id": "1", "flags": 1, "join_timestamp": "2026-01-01T00:00:00.000Z" });
   let sent = event(&link, "THREAD_CREATE", 2, &mine);
   assert_eq!((&sent[0]["t"], &sent[0]["d"]["newly_created"]), (&json!("THREAD_CREATE"), &json!(true)));
   assert!(held(50).is_some());
   // messages in it are known to be in the server
   let sent = event(&link, "MESSAGE_CREATE", 3, &json!({ "id": "60", "channel_id": "50", "content": "x", "author": { "id": "2" } }));
   assert_eq!((sent.len(), held(50).unwrap()["last_message_id"].clone()), (1, json!("60")));

   let sent = event(&link, "THREAD_MEMBERS_UPDATE", 4, &json!({
      "id": "50", "guild_id": "10", "member_count": 1, "removed_member_ids": ["1"],
      "added_members": [{ "id": "50", "user_id": "2", "flags": 0, "member": { "user": { "id": "2" } }, "presence": null }],
   }));
   let update = &sent[0]["d"];
   assert_eq!((&update["removed_member_ids"], &update["added_members"][0]["user_id"]), (&json!(["1"]), &json!("2")));
   assert!(held(50).unwrap().get("member").is_none());

   let member = json!({ "id": "51", "user_id": "1", "guild_id": "10", "flags": 2, "muted": true, "mute_config": null });
   let sync = json!({ "guild_id": "10", "threads": [thread("51")], "members": [member] });
   let sent = event(&link, "THREAD_LIST_SYNC", 5, &sync);
   assert_eq!((&sent[0]["d"]["threads"][0]["id"], &sent[0]["d"]["members"][0]["muted"]), (&json!("51"), &json!(true)));
   assert!(sent[0]["d"].get("channel_ids").is_none() && held(50).is_none());
   assert_eq!(held(51).unwrap()["member"]["muted"], true);
   // only the threads of a channel that is named are replaced
   event(&link, "THREAD_LIST_SYNC", 6, &json!({ "guild_id": "10", "channel_ids": ["12"], "threads": [], "members": [] }));
   assert!(held(51).is_some());
   let sent = event(&link, "THREAD_DELETE", 7, &json!({ "id": "51", "guild_id": "10", "parent_id": "11", "type": 11 }));
   assert_eq!((&sent[0]["d"], held(51)), (&json!({ "id": "51", "guild_id": "10", "parent_id": "11", "type": 11 }), None));

   event(&link, "THREAD_CREATE", 8, &thread("52"));
   event(&link, "CHANNEL_DELETE", 9, &json!({ "id": "11", "guild_id": "10", "type": 0 }));
   assert!(held(52).is_none() && link.shared.account.state().guild_of(52).is_none());
}

#[test]
fn asks_what_is_unread_in_a_forum() {
   let link = signed_in();
   let posts: Vec<Value> = (1..=41).map(|post| json!({ "thread_id": post, "ack_message_id": "5" })).collect();
   let asked = json!({ "op": 28, "d": { "guild_id": "10", "channel_id": "11", "threads": posts } });
   let sent = read(&link.up(asked.to_string().as_bytes()));
   assert_eq!((sent.len(), &sent[0]["op"], &sent[1]["d"]["threads"]), (2, &json!(28), &json!([{ "thread_id": "41", "ack_message_id": "5" }])));
   let told = json!({ "guild_id": "10", "channel_id": "11", "threads": [{ "thread_id": "1", "count": 3 }, { "thread_id": "2", "missing": true }] });
   assert_eq!(event(&link, "FORUM_UNREADS", 2, &told)[0]["d"], told);
}

#[test]
fn a_server_sent_again_brings_its_new_threads_and_stages() {
   let link = signed_in();
   event(&link, "THREAD_CREATE", 2, &thread("50"));
   let mut again = ready("two")["guilds"][0].clone();
   let mut joined = thread("51");
   joined["member"] = json!({ "flags": 1, "join_timestamp": "2026-01-01T00:00:00.000Z" });
   again["threads"] = json!([joined]);
   again["stage_instances"] = json!([{ "id": "70", "guild_id": "10", "channel_id": "11", "topic": "talk", "privacy_level": 2 }]);
   let sent = event(&link, "GUILD_SYNC", 3, &again);
   let names: Vec<_> = sent.iter().map(|frame| (frame["t"].as_str().unwrap(), frame["d"]["id"].as_str().unwrap_or_default())).collect();
   assert!(names.contains(&("THREAD_CREATE", "51")) && names.contains(&("STAGE_INSTANCE_CREATE", "70")), "{names:?}");
   // this only lists the joined ones, so the other one is still open
   assert!(!names.iter().any(|(name, _)| *name == "THREAD_DELETE"));
   again["stage_instances"] = json!([]);
   let sent = event(&link, "GUILD_SYNC", 4, &again);
   assert_eq!((sent.len(), &sent[0]["t"]), (1, &json!("STAGE_INSTANCE_DELETE")));
}

#[test]
fn unknown_and_foreign_events_are_dropped() {
   let link = signed_in();
   for name in ["VOICE_SERVER_UPDATE", "GUILD_HEALTH_UPDATE", "USER_PINNED_DMS_UPDATE", "SOMETHING_NEW"] {
      assert_eq!(event(&link, name, 2, &json!({ "channel_id": "11", "guild_id": "10" })).len(), 0, "{name}");
   }
   let note = json!({ "id": "50", "channel_id": "1", "author": { "id": "1", "username": "me" }, "type": 0, "content": "" });
   assert_eq!(event(&link, "MESSAGE_CREATE", 2, &note).len(), 0);
   assert_eq!(event(&link, "MESSAGE_ACK", 2, &json!({ "channel_id": "1", "message_id": "50" })).len(), 0);
   assert_eq!(event(&link, "CHANNEL_CREATE", 2, &json!({ "id": "13", "type": 999 })).len(), 0);
   let made_up = json!({ "id": "50", "channel_id": "11", "type": 99 });
   assert_eq!(event(&link, "MESSAGE_CREATE", 2, &made_up).len(), 0);
}

#[test]
fn every_single_event_survives_odd_data() {
   let link = signed_in();
   let known = [
      "GUILD_CREATE", "GUILD_SYNC", "GUILD_DELETE", "RELATIONSHIP_REMOVE", "CHANNEL_DELETE", "GUILD_MEMBER_LIST_UPDATE",
      "CHANNEL_UPDATE_BULK", "GUILD_ROLE_UPDATE_BULK", "MESSAGE_REACTION_ADD_MANY", "MESSAGE_POLL_VOTE_ADD_MANY",
   ];
   for name in super::dispatch::names().chain(known) {
      if matches!(name, "RESUMED" | "USER_UPDATE" | "USER_SETTINGS_UPDATE" | "USER_GUILD_SETTINGS_UPDATE") {
         continue;
      }
      for odd in [json!({}), json!(null), json!("x"), json!({ "id": null, "guild_id": [], "user": 3, "channel_id": {} })] {
         assert_eq!(event(&link, name, 2, &odd).len(), 0, "{name} {odd}");
      }
   }
}

#[test]
fn messages_and_what_is_about_them() {
   let link = signed_in();
   let message = json!({
      "id": "50", "channel_id": "11", "guild_id": "10", "type": 0, "content": "hi",
      "author": { "id": "2", "username": "two" }, "timestamp": "2026-01-01T00:00:00.000Z",
   });
   let sent = event(&link, "MESSAGE_CREATE", 4, &message);
   assert_eq!((names(&sent), &sent[0]["s"]), (vec!["MESSAGE_CREATE"], &json!(4)));
   assert_eq!(sent[0]["d"]["content"], "hi");
   let sent = event(&link, "MESSAGE_ACK", 5, &json!({ "channel_id": "11", "message_id": "50", "mention_count": 0, "version": "7", "manual": null }));
   assert_eq!(sent[0]["d"], json!({
      "channel_id": "11", "message_id": "50", "mention_count": 0, "version": 7, "manual": false, "flags": 0, "last_viewed": null,
   }));
   let sent = event(&link, "MESSAGE_DELETE", 6, &json!({ "id": "50", "channel_id": "11", "content": "hi", "author_id": "2" }));
   assert_eq!(sent[0]["d"], json!({ "id": "50", "channel_id": "11" }));
   let many = json!({ "channel_id": "11", "message_id": "50", "votes": [{ "user_id": "2", "answer_id": 1 }, { "answer_id": 1 }] });
   let sent = event(&link, "MESSAGE_POLL_VOTE_ADD_MANY", 7, &many);
   assert_eq!(names(&sent), ["MESSAGE_POLL_VOTE_ADD"]);
   assert_eq!(sent[0]["d"]["answer_id"], 1);
   let many = json!({ "channel_id": "11", "message_id": "50", "reactions": [
      { "user_id": "2", "emoji": { "name": "x" } }, { "user_id": "3", "emoji": { "name": "x" } },
   ] });
   let sent = event(&link, "MESSAGE_REACTION_ADD_MANY", 8, &many);
   assert!(sent.len() == 2 && sent.iter().all(|frame| frame["s"] == 8 && frame["d"]["message_id"] == "50"));
}

#[test]
fn relationships_say_what_they_were() {
   let link = signed_in();
   let sent = event(&link, "RELATIONSHIP_UPDATE", 2, &json!({ "id": "2", "type": 1 }));
   assert_eq!((&sent[0]["d"]["type"], &sent[0]["d"]["should_notify"]), (&json!(1), &json!(false)));
   let sent = event(&link, "RELATIONSHIP_REMOVE", 3, &json!({ "id": "2" }));
   assert_eq!(sent[0]["d"], json!({ "id": "2", "type": 1, "nickname": "deux", "user_ignored": false }));
}

#[test]
fn settings_come_as_discords() {
   let link = signed_in();
   let sent = event(&link, "USER_SETTINGS_UPDATE", 2, &json!({ "status": "idle" }));
   assert_eq!(names(&sent), ["USER_SETTINGS_PROTO_UPDATE"]);
   assert!(sent[0]["d"]["settings"]["proto"].is_string());
   assert_eq!((&sent[0]["d"]["settings"]["type"], &sent[0]["d"]["partial"]), (&json!(1), &json!(false)));
}

#[test]
fn a_closed_dm_keeps_its_people() {
   let link = signed_in();
   let sent = event(&link, "CHANNEL_DELETE", 2, &json!({ "id": "20", "type": 1 }));
   assert_eq!(sent[0]["d"]["recipients"][0]["id"], "2");
}

#[test]
fn bulk_changes_come_one_by_one() {
   let link = signed_in();
   let bulk = json!({ "guild_id": "10", "channels": [{ "id": "11", "type": 0, "position": 1 }, { "id": "12", "type": 0, "position": 0 }] });
   let sent = event(&link, "CHANNEL_UPDATE_BULK", 2, &bulk);
   assert_eq!(names(&sent), ["CHANNEL_UPDATE", "CHANNEL_UPDATE"]);
   assert!(sent.iter().all(|frame| frame["d"]["guild_id"] == "10" && frame["s"] == 2));
   let bulk = json!({ "guild_id": "10", "roles": [{ "id": "10", "name": "a", "permissions": "0" }, { "id": "14", "name": "b", "permissions": "0" }] });
   let sent = event(&link, "GUILD_ROLE_UPDATE_BULK", 3, &bulk);
   assert_eq!(names(&sent), ["GUILD_ROLE_UPDATE", "GUILD_ROLE_UPDATE"]);
   assert_eq!((&sent[1]["d"]["guild_id"], &sent[1]["d"]["role"]["id"]), (&json!("10"), &json!("14")));
}

#[test]
fn a_server_sent_again_becomes_what_is_new() {
   let link = signed_in();
   assert_eq!(event(&link, "GUILD_SYNC", 2, &guild("30", 900, &["31"])).len(), 0);
   let mut newer = guild("30", 901, &["31", "32"]);
   newer["roles"].as_array_mut().unwrap().push(json!({ "id": "33", "name": "new", "permissions": "0" }));
   newer["emojis"] = json!([{ "id": "34", "name": "blob", "animated": false }]);
   newer["members"][0]["roles"] = json!(["33"]);
   newer["channels"][0]["last_message_id"] = json!("9");
   let sent = event(&link, "GUILD_SYNC", 3, &newer);
   assert_eq!(names(&sent), [
      "GUILD_ROLE_CREATE", "CHANNEL_CREATE", "GUILD_EMOJIS_UPDATE", "GUILD_MEMBER_UPDATE", "PASSIVE_UPDATE_V2",
   ]);
   assert_eq!((&sent[1]["d"]["guild_id"], &sent[1]["d"]["last_message_id"]), (&json!("30"), &json!("5")));
   assert_eq!(sent[4]["d"]["updated_channels"], json!([{ "id": "31", "last_message_id": "9" }]));
   let sent = event(&link, "GUILD_SYNC", 4, &guild("30", 900, &["31"]));
   assert_eq!(names(&sent), ["GUILD_ROLE_DELETE", "CHANNEL_DELETE", "GUILD_EMOJIS_UPDATE", "GUILD_MEMBER_UPDATE"]);
   assert_eq!(sent[0]["d"], json!({ "guild_id": "30", "role_id": "33" }));
}

#[test]
fn an_outage_ends_with_the_whole_server() {
   let link = signed_in();
   let sent = event(&link, "GUILD_SYNC", 2, &json!({ "id": "10", "unavailable": true }));
   assert_eq!((names(&sent), &sent[0]["d"]["unavailable"]), (vec!["GUILD_DELETE"], &json!(true)));
   assert_eq!(event(&link, "GUILD_DELETE", 3, &json!({ "id": "10", "unavailable": true })).len(), 0);
   assert_eq!(names(&event(&link, "GUILD_CREATE", 4, &guild("10", 3, &["11"]))), ["GUILD_CREATE"]);
   assert_eq!(event(&link, "GUILD_CREATE", 5, &guild("10", 3, &["11"])).len(), 0);
   let sent = event(&link, "GUILD_DELETE", 6, &json!({ "id": "10" }));
   assert_eq!(sent[0]["d"], json!({ "id": "10" }));
   // which Fluxer says of a deleted server too
   assert_eq!(event(&link, "GUILD_DELETE", 7, &json!({ "id": "10", "unavailable": true })).len(), 0);
   assert_eq!(names(&event(&link, "GUILD_CREATE", 8, &guild("10", 3, &["11"]))), ["GUILD_CREATE"]);
}

#[test]
fn what_got_lost_comes_again() {
   let account = Arc::new(Account::new(1));
   let first = Link::new(account.clone(), RELAY);
   first.up(br#"{"op":2,"d":{"token":"flx_x","properties":{}}}"#);
   event(&first, "READY", 1, &ready("lost"));
   event(&first, "TYPING_START", 2, &json!({ "channel_id": "11", "user_id": "2", "timestamp": 1 }));
   assert_eq!(event(&first, "GUILD_SYNC", 3, &guild("30", 900, &["31"])).len(), 0);
   let resume = |seq: u64| {
      let link = Link::new(account.clone(), RELAY);
      let asked = up(&link, 6, &json!({ "token": "flx_x", "session_id": "lost", "seq": seq }));
      (link, asked[0]["d"]["seq"].clone())
   };
   // Phoenix never heard of 3, so it isn't missing
   assert_eq!(resume(2).1, 3);
   // it did miss this one, although the account knows of the server
   assert_eq!(names(&event(&first, "GUILD_CREATE", 4, &guild("40", 3, &["41"]))), ["GUILD_CREATE"]);
   let (second, seq) = resume(2);
   assert_eq!(seq, 2);
   assert_eq!(names(&event(&second, "GUILD_CREATE", 4, &guild("40", 3, &["41"]))), ["GUILD_CREATE"]);
   assert_eq!(event(&second, "GUILD_CREATE", 5, &guild("40", 3, &["41"])).len(), 0);
}

#[test]
fn an_age_limit_reaches_the_channels_below() {
   let link = signed_in();
   let category = |limit: &Value| json!({ "id": "12", "guild_id": "10", "type": 4, "name": "c", "nsfw_override": limit });
   event(&link, "CHANNEL_UPDATE", 2, &category(&Value::Null));
   event(&link, "CHANNEL_UPDATE", 3, &json!({ "id": "11", "guild_id": "10", "type": 0, "parent_id": "12" }));
   let sent = event(&link, "CHANNEL_UPDATE", 4, &category(&json!(true)));
   let told: Vec<_> = sent.iter().map(|sent| (&sent["d"]["id"], &sent["d"]["nsfw"])).collect();
   assert_eq!(told, [(&json!("12"), &json!(true)), (&json!("11"), &json!(true))]);
   assert_eq!(event(&link, "CHANNEL_UPDATE", 5, &category(&json!(true))).len(), 1);
   event(&link, "CHANNEL_UPDATE", 6, &category(&Value::Null));
   let sent = event(&link, "GUILD_UPDATE", 7, &json!({ "id": "10", "nsfw": true }));
   assert_eq!(names(&sent), ["GUILD_UPDATE", "CHANNEL_UPDATE", "CHANNEL_UPDATE"]);
}

#[test]
fn a_friend_is_added_again() {
   let link = signed_in();
   let sent = event(&link, "RELATIONSHIP_ADD", 2, &json!({ "id": "5", "type": 4, "user": { "id": "5", "username": "five" } }));
   assert_eq!((names(&sent), &sent[0]["d"]["should_notify"]), (vec!["RELATIONSHIP_ADD"], &json!(false)));
   let sent = event(&link, "RELATIONSHIP_UPDATE", 3, &json!({ "id": "5", "type": 1 }));
   assert_eq!((names(&sent), &sent[0]["d"]["should_notify"]), (vec!["RELATIONSHIP_ADD"], &json!(true)));
   assert_eq!(names(&event(&link, "RELATIONSHIP_UPDATE", 4, &json!({ "id": "5", "nickname": "v" }))), ["RELATIONSHIP_UPDATE"]);
   let sent = event(&link, "RELATIONSHIP_ADD", 5, &json!({ "id": "6", "type": 3, "user": { "id": "6", "username": "six" } }));
   assert_eq!(sent[0]["d"]["should_notify"], true);
}

#[test]
fn quiet_servers_say_what_is_unread() {
   let link = signed_in();
   let sent = event(&link, "PASSIVE_UPDATES", 2, &json!({ "guild_id": "30", "channels": { "31": "77", "32": null } }));
   assert_eq!(names(&sent), ["PASSIVE_UPDATE_V2"]);
   assert_eq!(sent[0]["d"]["updated_channels"], json!([{ "id": "31", "last_message_id": "77" }]));
   assert_eq!(event(&link, "PASSIVE_UPDATES", 3, &json!({ "guild_id": "30", "channels": {} })).len(), 0);
}

#[test]
fn people_who_left_have_a_name() {
   let link = signed_in();
   let sent = event(&link, "GUILD_MEMBER_REMOVE", 2, &json!({ "guild_id": "10", "user": { "id": "2" } }));
   assert_eq!(sent[0]["d"]["user"]["username"], "two");
   let sent = event(&link, "GUILD_BAN_ADD", 3, &json!({ "guild_id": "10", "user": { "id": "88" } }));
   assert!(sent[0]["d"]["user"]["username"].is_string());
}

#[test]
fn a_chunk_is_whole() {
   let link = signed_in();
   let chunk = json!({ "guild_id": "10", "members": [{ "user": { "id": "5", "username": "five" }, "roles": [] }, {}], "nonce": "n" });
   let sent = event(&link, "GUILD_MEMBERS_CHUNK", 2, &chunk);
   assert_eq!(sent[0]["d"]["members"].as_array().unwrap().len(), 1);
   assert_eq!((&sent[0]["d"]["not_found"], &sent[0]["d"]["chunk_count"]), (&json!([]), &json!(1)));
   assert_eq!(sent[0]["d"]["nonce"], "n");
   let sent = event(&link, "GUILD_MEMBER_REMOVE", 3, &json!({ "guild_id": "10", "user": { "id": "5" } }));
   assert_eq!(sent[0]["d"]["user"]["username"], "five");
}

fn list(guild: &str, channel: &str) -> Value {
   json!({ "subscriptions": { guild: { "typing": true, "channels": { channel: [[0, 99]] } } } })
}

#[test]
fn asks_by_itself_go_along_or_out() {
   let link = signed_in();
   assert_eq!(up(&link, 37, &list("10", "11")).len(), 1);
   let update = json!({ "guild_id": "10", "channel_id": "11", "id": "11", "member_count": 1, "online_count": 1,
      "groups": [], "ops": [{ "op": "SYNC", "range": [0, 99], "items": [{ "member": { "user": { "id": "2", "username": "two" }, "roles": [] } }] }] });
   assert_eq!(names(&event(&link, "GUILD_MEMBER_LIST_UPDATE", 2, &update)), ["GUILD_MEMBER_LIST_UPDATE"]);
   // without a way to send, the statuses go with the next heartbeat
   let sent = up(&link, 1, &json!(2));
   assert_eq!(sent[1], json!({ "op": 14, "d": { "subscriptions": { "10": { "members": ["2"] } } } }));

   let said = Arc::new(Mutex::new(Vec::new()));
   let heard = said.clone();
   link.sends_with(move |frame| heard.lock().unwrap().push(frame));
   assert_eq!(up(&link, 37, &list("30", "31")).len(), 0);
   let said = read(&said.lock().unwrap());
   assert_eq!(said.len(), 1);
   assert_eq!(said[0]["d"]["subscriptions"]["30"]["active"], true);
}

#[test]
fn a_server_that_grows_stays_awake() {
   let link = link();
   link.up(br#"{"op":2,"d":{"token":"flx_x"}}"#);
   let mut begins = ready("grows");
   begins["guilds"][0]["member_count"] = json!(248);
   event(&link, "READY", 1, &begins);
   up(&link, 37, &list("10", "11"));
   let joined = |who: &str| json!({ "guild_id": "10", "user": { "id": who, "username": who }, "roles": [] });
   event(&link, "GUILD_MEMBER_ADD", 2, &joined("100"));
   assert_eq!(up(&link, 1, &json!(2)).len(), 1);
   event(&link, "GUILD_MEMBER_ADD", 3, &joined("101"));
   assert_eq!(up(&link, 1, &json!(3))[1]["d"]["subscriptions"]["10"]["active"], true);
}

#[test]
fn an_opened_channel_reaches_its_connection() {
   let link = Link::new(account(4_001), RELAY);
   let said = Arc::new(Mutex::new(Vec::new()));
   let heard = said.clone();
   link.sends_with(move |frame| heard.lock().unwrap().push(frame));
   opened(4_001, 31);
   link.up(br#"{"op":2,"d":{"token":"flx_x"}}"#);
   event(&link, "READY", 1, &ready("opens"));
   opened(4_001, 31);
   opened(4_002, 31);
   opened(4_001, 404);
   let said = read(&said.lock().unwrap());
   assert_eq!(said.len(), 1);
   assert_eq!(said[0]["d"]["subscriptions"]["30"]["active"], true);
}

#[test]
fn a_resumed_session_knows_what_it_asked_for() {
   let shared = Arc::new(Account::new(1));
   let first = Link::new(shared.clone(), RELAY);
   first.up(br#"{"op":2,"d":{"token":"flx_x"}}"#);
   event(&first, "READY", 1, &ready("comes back"));
   up(&first, 37, &list("10", "11"));
   drop(first);
   let second = Link::new(shared, RELAY);
   up(&second, 6, &json!({ "token": "flx_x", "session_id": "comes back", "seq": 1 }));
   assert_eq!(event(&second, "RESUMED", 2, &json!({}))[0]["d"], json!({ "_trace": [] }));
   let sent = up(&second, 37, &list("10", "12"));
   assert_eq!(sent[0]["d"]["subscriptions"]["10"]["member_list_channels"]["11"], json!([]));
}

#[test]
fn closes_tell_phoenix_what_to_do() {
   let fresh = link();
   fresh.up(br#"{"op":2,"d":{"token":"flx_x"}}"#);
   assert_eq!((fresh.closed(4004).code, fresh.closed(4004).first.len()), (4004, 0));
   assert_eq!((fresh.closed(4008).code, fresh.closed(4008).wait), (4008, Some(PAUSE)));

   let back = link();
   back.up(br#"{"op":6,"d":{"token":"flx_x","session_id":"a","seq":1}}"#);
   let closed = back.closed(4004);
   assert_eq!((closed.code, closed.first), (4000, vec![NO_SESSION.to_vec()]));

   let open = signed_in();
   assert_eq!(open.closed(4004).code, 4004);
   assert_eq!((open.closed(4007).code, open.closed(4007).first.len()), (4000, 1));
   assert_eq!(open.closed(4008).wait, None);
   assert_eq!(open.closed_over(4008, "Identify rate limited").wait, Some(PAUSE));
   for code in [1000, 1001, 1006, 1009, 4000, 4001, 4002, 4003, 4010, 4012] {
      assert_eq!(open.closed(code).code, 4000);
   }
   assert_eq!((open.closed(4005).code, open.closed(4009).code), (4005, 4009));
   assert_eq!([1000, 1001, 1006, 1005, 4000].map(Link::left), [1000, 1001, 4000, 4000, 4000]);
}

#[test]
fn tells_of_favourite_gifs() {
   let link = signed_in();
   let gif = json!({ "item": { "id": "5", "kind": "gif", "url": "https://x.test/a.gif" }, "version": "2" });
   assert_eq!(event(&link, "FAVORITE_ITEM_CREATE", 2, &gif).len(), 0);
   link.shared.account.state().favorites.reading = Reading::Done;
   let told = event(&link, "FAVORITE_ITEM_CREATE", 3, &gif);
   assert_eq!((told.len(), &told[0]["t"], &told[0]["s"]), (1, &json!("USER_SETTINGS_PROTO_UPDATE"), &json!(3)));
   assert_eq!(told[0]["d"]["settings"]["type"], 2);
   let gifs = favorites::read(told[0]["d"]["settings"]["proto"].as_str().unwrap()).unwrap();
   assert_eq!(gifs[0].url, "https://x.test/a.gif");
   // the same again is no news
   assert_eq!(event(&link, "FAVORITE_ITEM_CREATE", 4, &gif).len(), 0);
   // a change that came from somewhere else goes along with the next heartbeat
   link.shared.account.state().keep_gifs(&[]);
   let told = read(&link.down(br#"{"op":11}"#));
   assert_eq!((told.len(), &told[0]["op"], &told[1]["s"]), (2, &json!(11), &json!(4)));
   assert_eq!(read(&link.down(br#"{"op":11}"#)).len(), 1);
}

fn grant(line: &str, guild: Option<&str>, channel: &str) -> Value {
   let mut out = json!({
      "token": "secret", "endpoint": "wss://voice.example.org/livekit", "connection_id": line, "channel_id": channel,
   });
   if let Some(guild) = guild {
      out["guild_id"] = json!(guild);
   }
   out
}

fn talks(line: &str, user: &str, channel: Option<&str>, session: &str) -> Value {
   json!({
      "guild_id": "10", "channel_id": channel, "user_id": user, "connection_id": line, "session_id": session,
      "member": { "user": { "id": user, "username": "someone" }, "roles": [], "joined_at": "2026-01-01T00:00:00.000Z" },
      "self_mute": false, "self_deaf": false, "self_video": false, "self_stream": false, "viewer_stream_keys": [],
   })
}

fn join(guild: Option<&str>, channel: Option<&str>, mute: bool) -> Value {
   json!({ "guild_id": guild, "channel_id": channel, "self_mute": mute, "self_deaf": false, "self_video": false, "flags": 2 })
}

#[test]
fn joins_and_leaves_voice() {
   let link = signed_in();
   let sent = up(&link, 4, &join(Some("10"), Some("11"), false));
   assert_eq!(sent[0]["d"]["channel_id"], "11");
   assert!(sent.len() == 1 && sent[0]["d"].get("connection_id").is_none());
   // the number of the connection isn't known yet, and another join would make a second one
   assert_eq!(up(&link, 4, &join(Some("10"), Some("11"), true)).len(), 0);

   let heard = event(&link, "VOICE_SERVER_UPDATE", 2, &grant("line-a", Some("10"), "11"));
   let names: Vec<_> = heard.iter().map(|frame| frame["t"].as_str().unwrap()).collect();
   assert_eq!(names, ["VOICE_STATE_UPDATE", "VOICE_SERVER_UPDATE"]);
   assert_eq!((&heard[0]["d"]["session_id"], &heard[0]["d"]["self_mute"]), (&json!("abc"), &json!(true)));
   let (key, address) = (heard[1]["d"]["token"].as_str().unwrap(), heard[1]["d"]["endpoint"].as_str().unwrap());
   assert_eq!(address, format!("ws://127.0.0.1:1/l/{key}"));
   let Some(crate::voice::Pass::Call(held)) = crate::voice::pass(key) else {
      panic!("no way in");
   };
   assert_eq!((held.token.as_str(), held.line.as_str(), held.user), ("secret", "line-a", 1));

   // what Phoenix wanted in the meantime went out with the grant
   let sent = up(&link, 1, &json!(null));
   assert_eq!((&sent[1]["d"]["connection_id"], &sent[1]["d"]["self_mute"]), (&json!("line-a"), &json!(true)));
   // the same again means that Phoenix can't get through
   let sent = up(&link, 4, &join(Some("10"), Some("11"), true));
   assert_eq!((sent.len(), &sent[0]["d"]["channel_id"]), (2, &Value::Null));
   assert!(sent[1]["d"].get("connection_id").is_none());
   assert_eq!(event(&link, "VOICE_STATE_UPDATE", 3, &talks("line-a", "1", None, "abc")).len(), 0);
   event(&link, "VOICE_SERVER_UPDATE", 4, &grant("line-b", Some("10"), "11"));

   // a server and a call can't share a connection
   let sent = up(&link, 4, &join(None, Some("20"), true));
   assert_eq!((&sent[0]["d"]["connection_id"], &sent[0]["d"]["guild_id"]), (&json!("line-b"), &json!("10")));
   assert_eq!((&sent[1]["d"]["channel_id"], &sent[1]["d"]["guild_id"]), (&json!("20"), &Value::Null));
   let heard = event(&link, "VOICE_SERVER_UPDATE", 5, &grant("line-c", None, "20"));
   assert_eq!((&heard[1]["d"]["guild_id"], &heard[1]["d"]["channel_id"]), (&Value::Null, &json!("20")));
   let sent = up(&link, 4, &join(None, None, false));
   assert_eq!((&sent[0]["d"]["channel_id"], &sent[0]["d"]["connection_id"]), (&Value::Null, &json!("line-c")));
   assert_eq!(up(&link, 4, &join(None, None, false)).len(), 0);
}

#[test]
fn says_why_a_call_was_refused() {
   let link = signed_in();
   let heard = Arc::new(Mutex::new(Vec::new()));
   let told = heard.clone();
   link.tells_with(move |why| told.lock().unwrap().push(why.to_owned()));
   up(&link, 4, &join(Some("10"), Some("11"), false));
   let refused = json!({ "op": 12, "d": { "code": "VOICE_CHANNEL_FULL", "message": "" } }).to_string();
   let back = read(&link.down(refused.as_bytes()));
   assert_eq!((&back[0]["t"], &back[0]["d"]["channel_id"]), (&json!("VOICE_STATE_UPDATE"), &Value::Null));
   assert_eq!(*heard.lock().unwrap(), ["This voice channel is full."]);
   for (new, why) in [(false, "encrypted"), (true, "new voice system")] {
      let error = json!({ "code": "VOICE_E2EE_REQUIRED", "fluxer_voice": new });
      assert!(crate::voice::refusal(&error).unwrap().contains(why));
   }
   let other = json!({ "op": 12, "d": { "code": "SOMETHING_ELSE" } }).to_string();
   assert_eq!(link.down(other.as_bytes()).len(), 0);
   // and the next one goes out right away
   assert_eq!(up(&link, 4, &join(Some("10"), Some("12"), false)).len(), 1);
}

#[test]
fn waits_in_line_for_a_stage() {
   let link = signed_in();
   let sent = Arc::new(Mutex::new(Vec::new()));
   let out = sent.clone();
   link.sends_with(move |frame| out.lock().unwrap().push(frame));
   up(&link, 4, &join(Some("10"), Some("11"), false));
   assert_eq!(event(&link, "VOICE_JOIN_QUEUED", 2, &json!({ "retry_after_ms": 0 })).len(), 0);
   std::thread::sleep(std::time::Duration::from_millis(400));
   let again = read(&sent.lock().unwrap());
   assert_eq!((again.len(), &again[0]["d"]["channel_id"]), (1, &json!("11")));
}

#[test]
fn a_running_call_stays_as_it_is() {
   let link = signed_in();
   up(&link, 4, &join(Some("10"), Some("11"), false));
   let heard = event(&link, "VOICE_SERVER_UPDATE", 2, &grant("line-r", Some("10"), "11"));
   crate::voice::note_joined(heard[1]["d"]["token"].as_str().unwrap(), true);
   assert_eq!(up(&link, 4, &join(Some("10"), Some("11"), false)).len(), 0);
}

#[test]
fn shows_one_connection_per_person() {
   let link = signed_in();
   let shown = |line: &str, channel: Option<&str>, seq: u64| {
      let heard = event(&link, "VOICE_STATE_UPDATE", seq, &talks(line, "2", channel, line));
      heard[0]["d"]["channel_id"].clone()
   };
   assert_eq!(shown("phone", Some("11"), 2), "11");
   assert_eq!(shown("laptop", Some("12"), 3), "12");
   // the one that is left still counts
   assert_eq!(shown("laptop", None, 4), "11");
   assert_eq!(shown("phone", None, 5), Value::Null);
}

#[test]
fn shares_and_watches_screens() {
   let link = signed_in();
   up(&link, 4, &join(Some("10"), Some("11"), false));
   event(&link, "VOICE_SERVER_UPDATE", 2, &grant("line-a", Some("10"), "11"));
   event(&link, "VOICE_STATE_UPDATE", 3, &talks("line-a", "1", Some("11"), "abc"));

   let sent = up(&link, 18, &json!({ "type": "guild", "guild_id": "10", "channel_id": "11" }));
   assert_eq!((&sent[0]["op"], &sent[0]["d"]["self_stream"]), (&json!(4), &json!(true)));
   let back = read(&link.answers());
   assert_eq!((&back[0]["t"], &back[0]["d"]["stream_key"]), (&json!("STREAM_CREATE"), &json!("guild:10:11:1")));
   assert_eq!(back[1]["t"], "STREAM_SERVER_UPDATE");
   assert_eq!(link.answers().len(), 0);

   let mut theirs = talks("line-b", "2", Some("11"), "else");
   (theirs["self_stream"], theirs["viewer_stream_keys"]) = (json!(true), json!(["10:11:line-a"]));
   let heard = event(&link, "VOICE_STATE_UPDATE", 4, &theirs);
   assert_eq!((&heard[1]["t"], &heard[1]["d"]["viewer_ids"]), (&json!("STREAM_UPDATE"), &json!(["2"])));
   let sent = up(&link, 20, &json!({ "stream_key": "guild:10:11:2" }));
   assert_eq!(sent[0]["d"]["viewer_stream_keys"], json!(["10:11:line-b"]));
   let key = read(&link.answers())[1]["d"]["token"].as_str().unwrap().to_owned();
   assert!(matches!(crate::voice::pass(&key), Some(crate::voice::Pass::Screen { of: Some(of), .. }) if of == "line-b"));

   // a mute in between changes none of it
   let sent = up(&link, 4, &join(Some("10"), Some("11"), true));
   assert_eq!((&sent[0]["d"]["self_stream"], &sent[0]["d"]["viewer_stream_keys"]), (&json!(true), &json!(["10:11:line-b"])));
   theirs["self_stream"] = json!(false);
   let heard = event(&link, "VOICE_STATE_UPDATE", 5, &theirs);
   assert_eq!((&heard[1]["t"], &heard[1]["d"]["stream_key"]), (&json!("STREAM_DELETE"), &json!("guild:10:11:2")));
   let sent = up(&link, 19, &json!({ "stream_key": "guild:10:11:1" }));
   assert_eq!(sent[0]["d"]["self_stream"], false);
   assert_eq!(up(&link, 20, &json!({ "stream_key": "guild:10:11:2" })).len(), 0);
   assert_eq!(read(&link.answers()).last().unwrap()["d"]["reason"], "stream_ended");
}

#[test]
fn voice_comes_with_the_servers() {
   let link = link();
   link.up(br#"{"op":2,"d":{"token":"flx_x","properties":{}}}"#);
   let mut all = ready("abc");
   all["guilds"][0]["voice_states"] = json!([talks("line-b", "7", Some("11"), "else")]);
   let heard = event(&link, "READY", 1, &all);
   let more = &heard[1]["d"];
   assert_eq!((&more["guilds"][0]["voice_states"][0]["user_id"], &more["merged_members"][0][0]["user_id"]), (&json!("7"), &json!("7")));
   assert!(heard[0]["d"]["users"].as_array().unwrap().iter().any(|user| user["id"] == "7"));

   let mut again = all["guilds"][0].clone();
   again["voice_states"] = json!([talks("line-c", "8", Some("12"), "else")]);
   let heard = event(&link, "GUILD_SYNC", 2, &again);
   let mut moved: Vec<_> = heard.iter().map(|frame| (frame["d"]["user_id"].clone(), frame["d"]["channel_id"].clone())).collect();
   moved.sort_by_key(|(user, _)| user.to_string());
   assert_eq!(moved, [(json!("7"), Value::Null), (json!("8"), json!("12"))]);
}
