//! Generic passwords shared by the iOS and macOS plugin hosts.

use security_framework::{
   base::Error,
   passwords,
};

const NOT_FOUND: i32 = -25300;

fn reason(err: Error) -> String {
   if err.code() == -34018 {
      return "Discord needs a signing profile with keychain access".to_owned();
   }
   err.to_string()
}

pub fn get(owner: &str, name: &str) -> Result<Option<String>, String> {
   match passwords::get_generic_password(&format!("Sunbird plugin {owner}"), name) {
      Ok(bytes) => {
         String::from_utf8(bytes)
            .map(Some)
            .map_err(|err| err.to_string())
      },
      Err(err) if err.code() == NOT_FOUND => Ok(None),
      Err(err) => Err(reason(err)),
   }
}

pub fn set(owner: &str, name: &str, value: Option<&str>) -> Result<(), String> {
   let service = format!("Sunbird plugin {owner}");
   let Some(value) = value else {
      return match passwords::delete_generic_password(&service, name) {
         Err(err) if err.code() != NOT_FOUND => Err(reason(err)),
         _ => Ok(()),
      };
   };
   #[cfg(target_os = "ios")]
   {
      use security_framework::access_control::{
         ProtectionMode,
         SecAccessControl,
      };

      // Plugins keep running while locked. Never migrate the item to a new device.
      let mode = ProtectionMode::AccessibleAfterFirstUnlockThisDeviceOnly;
      let mut options = passwords::PasswordOptions::new_generic_password(&service, name);
      options.set_access_control(
         SecAccessControl::create_with_protection(Some(mode), 0).map_err(reason)?,
      );
      passwords::set_generic_password_options(value.as_bytes(), options).map_err(reason)
   }
   #[cfg(target_os = "macos")]
   passwords::set_generic_password(&service, name, value.as_bytes()).map_err(reason)
}
