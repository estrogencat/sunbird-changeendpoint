//! Offers the pinned Discord build (`discord_update`) in an OS notification,
//! once per pinned build: Later leaves it to the Updater tab's row, and only
//! a newer pin asks again. A download started there shows its progress in a
//! notification and asks for a restart once it is ready, where the OS
//! notifications have buttons and a bar (`phoenix_ui_desktop::notify_caps`).
//! Where they don't, a banner points at the Updater tab, whose row offers the
//! same build with its own bar. A press runs the same steps as that row's
//! buttons.

use std::{
   sync::{
      Mutex,
      PoisonError,
      atomic::{
         AtomicBool,
         Ordering,
      },
   },
   thread,
   time::{
      Duration,
      Instant,
   },
};

use phoenix_ui_desktop::{
   Ask,
   Progress,
};

use crate::{
   discord_pins::{
      SUNBIRD,
      once_per_pin,
   },
   discord_update::{
      self,
      Distro,
      State,
      mb,
   },
   notices::{
      self,
      Notice,
   },
};

const TAG: &str = "discord-update";
/// In Sunbird's home, the last pinned build the user was offered.
const PROMPTED: &str = "discord-update.prompted";
const DOWNLOAD: &str = "download";
const LATER: &str = "later";
const CANCEL: &str = "cancel";
const RESTART: &str = "restart";
const WHERE: &str = "User Settings -> Sunbird -> Updater";
/// How often the progress notification updates.
const STEP: Duration = Duration::from_secs(1);

/// Set while a download a notification started runs, so its progress and
/// outcome show there too.
static FOLLOWING: AtomicBool = AtomicBool::new(false);
static LAST_STEP: Mutex<Option<Instant>> = Mutex::new(None);
/// Whether the OS had no bar for this download, and the banner said so.
static POINTED: AtomicBool = AtomicBool::new(false);

/// Routes notification presses here. Runs once at startup.
pub fn install() {
   phoenix_ui_desktop::set_notification_handler(pressed);
}

fn pressed(tag: &str, button: &str) {
   match tag {
      TAG => {},
      crate::channel_gate::TAG => return crate::channel_gate::pressed(button),
      _ => return,
   }
   match button {
      DOWNLOAD => {
         follow();
         discord_update::download();
      },
      CANCEL => discord_update::cancel(),
      RESTART => discord_update::restart(),
      _ => {},
   }
}

/// Shows the progress and outcome of the download about to start in
/// notifications, for one started from a notification.
pub fn follow() {
   FOLLOWING.store(true, Ordering::Relaxed);
   POINTED.store(false, Ordering::Relaxed);
   *LAST_STEP.lock().unwrap_or_else(PoisonError::into_inner) = None;
}

/// Offers `distro` unless it or a newer build was offered before.
pub fn offer(distro: &Distro) {
   if !once_per_pin(PROMPTED, &distro.version) {
      return;
   }
   let title = format!("Discord update for Sunbird {SUNBIRD}");
   let body = format!(
      "Discord {}: {:.0} MB. Sunbird is tested with this build.",
      distro.version,
      mb(distro.size)
   );
   let asked = phoenix_ui_desktop::ask(&Ask {
      tag:     TAG,
      title:   &title,
      body:    &body,
      buttons: &[(DOWNLOAD, "Download"), (LATER, "Later")],
   });
   if !asked {
      banner(&title, &format!("{body} Download it from {WHERE}."));
   }
}

/// Follows a download a notification started, as `discord_update` moves it
/// along. Updates go out on threads of their own, since showing one can
/// wait on the OS and the download must not.
pub fn changed(state: &State) {
   if !FOLLOWING.load(Ordering::Relaxed) {
      return;
   }
   match state {
      State::Downloading { distro, done, .. } => {
         {
            let mut last = LAST_STEP.lock().unwrap_or_else(PoisonError::into_inner);
            if last.is_some_and(|at| at.elapsed() < STEP) {
               return;
            }
            *last = Some(Instant::now());
         }
         #[expect(clippy::cast_possible_truncation, reason = "a fraction in 0..=1")]
         let fraction = (mb(*done) / mb(distro.size).max(f64::EPSILON)) as f32;
         let status = format!("{:.0} of {:.0} MB", mb(*done), mb(distro.size));
         show_progress(
            format!("Downloading Discord {}", distro.version),
            status,
            fraction,
         );
      },
      State::Unpacking(distro) => {
         show_progress(
            format!("Downloading Discord {}", distro.version),
            "Checking and unpacking".to_owned(),
            1.0,
         );
      },
      State::Ready(label) => {
         FOLLOWING.store(false, Ordering::Relaxed);
         let title = format!("{label} is ready");
         thread::spawn(move || {
            let asked = phoenix_ui_desktop::ask(&Ask {
               tag:     TAG,
               title:   &title,
               body:    "Restart to apply.",
               buttons: &[(RESTART, "Restart")],
            });
            if !asked {
               banner(
                  &title,
                  &format!("Restart Discord from {WHERE} to apply it."),
               );
            }
         });
      },
      State::Failed(err) => {
         FOLLOWING.store(false, Ordering::Relaxed);
         replace_progress("Discord update failed".to_owned(), err.clone(), &[]);
      },
      State::Available(distro) => {
         // Canceled, which the row offers again, and so does this.
         FOLLOWING.store(false, Ordering::Relaxed);
         replace_progress(
            "Discord download canceled".to_owned(),
            format!("Discord {}: {:.0} MB.", distro.version, mb(distro.size)),
            &[(DOWNLOAD, "Download")],
         );
      },
      _ => {},
   }
}

/// Puts `title` in place of the progress notification, or shows it plainly.
fn replace_progress(title: String, body: String, buttons: &'static [(&'static str, &'static str)]) {
   thread::spawn(move || {
      let asked = phoenix_ui_desktop::ask(&Ask {
         tag: TAG,
         title: &title,
         body: &body,
         buttons,
      });
      if !asked {
         phoenix_ui_desktop::notify(&title, Some(&body));
      }
   });
}

fn show_progress(title: String, status: String, fraction: f32) {
   thread::spawn(move || {
      let shown = phoenix_ui_desktop::progress(&Progress {
         tag: TAG,
         title: &title,
         status: &status,
         fraction,
         button: Some((CANCEL, "Cancel")),
      });
      if !shown && !POINTED.swap(true, Ordering::Relaxed) {
         phoenix_ui_desktop::notify(&title, Some(&format!("Its progress shows in {WHERE}.")));
      }
   });
}

/// A banner inside Discord that stays until closed, or the OS's plain
/// notification before banners can draw.
fn banner(title: &str, body: &str) {
   let notice = Notice {
      duration: None,
      ..Notice::plain("Sunbird", title, Some(body))
   };
   if notices::show(notice).is_none() {
      phoenix_ui_desktop::notify(title, Some(body));
   }
}
