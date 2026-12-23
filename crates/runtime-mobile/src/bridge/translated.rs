//! The bridge on an x86 emulator, which translates this ARM library.
//!
//! The translator runs every JNI call through ART's own function table as x86
//! code, so swapping a slot there crashes the app. Translated code gets its
//! own env on each thread though, and its own VM, which only point at that
//! table. Here those point at swapped copies instead, and each env is caught
//! when the VM hands it out.

use std::{
   ffi::c_void,
   sync::OnceLock,
};

use jni_sys::{
   JNI_OK,
   JNIEnv,
   JNINativeInterface__1_6,
   JavaVM,
   jint,
};

use crate::jvm::Table;

type AttachFn = unsafe extern "system" fn(*mut JavaVM, *mut *mut c_void, *mut c_void) -> jint;
type GetEnvFn = unsafe extern "system" fn(*mut JavaVM, *mut *mut c_void, jint) -> jint;

/// `JNIInvokeInterface`: three reserved words, then its functions.
#[repr(C)]
#[derive(Clone, Copy)]
struct VmTable {
   reserved:         [usize; 3],
   destroy:          usize,
   attach:           AttachFn,
   detach:           usize,
   get_env:          GetEnvFn,
   attach_as_daemon: AttachFn,
}

/// The table translated code calls through, with the bridge's filters in it.
static ENV_TABLE: OnceLock<Table> = OnceLock::new();
static VM_TABLES: OnceLock<(VmTable, VmTable)> = OnceLock::new();

/// Whether an x86 Android is running this library.
pub fn running() -> bool {
   crate::discord_update::property(c"ro.product.cpu.abi").is_some_and(|abi| abi.starts_with("x86"))
}

/// Has translated code on every thread call JNI through `table`.
///
/// # Safety
///
/// `vm` is the VM as translated code sees it, and `env` this thread's env.
pub unsafe fn attach(vm: *mut JavaVM, env: *mut JNIEnv, table: &JNINativeInterface__1_6) {
   if ENV_TABLE.set(Table(*table)).is_err() {
      return;
   }
   let slot = vm.cast::<*const VmTable>();
   // SAFETY: a VM starts with the pointer to its table, which has this layout
   // since JNI 1.4. Only translated code reads this one's pointer.
   unsafe {
      let original = **slot;
      let swapped = VmTable {
         attach: attach_thread,
         get_env,
         attach_as_daemon,
         ..original
      };
      let (_, swapped) = VM_TABLES.get_or_init(|| (original, swapped));
      slot.write(swapped);
      swap(env);
   }
}

/// Points `env` at the swapped table.
///
/// # Safety
///
/// `env` is this thread's env as translated code sees it.
pub unsafe fn swap(env: *mut JNIEnv) {
   if let Some(table) = ENV_TABLE.get() {
      // SAFETY: an env starts with the pointer to its table, and only this
      // thread reads it.
      unsafe { env.cast::<*const JNINativeInterface__1_6>().write(&raw const table.0) };
   }
}

/// Swaps the env a VM call wrote to `env`.
///
/// # Safety
///
/// `env` is what the call that answered `result` was given.
unsafe fn handed_out(env: *mut *mut c_void, result: jint) -> jint {
   // SAFETY: JNI_OK means the call wrote this thread's env.
   unsafe {
      if result == JNI_OK && !env.is_null() && !(*env).is_null() {
         swap((*env).cast());
      }
   }
   result
}

unsafe extern "system" fn attach_thread(
   vm: *mut JavaVM,
   env: *mut *mut c_void,
   args: *mut c_void,
) -> jint {
   let Some((original, _)) = VM_TABLES.get() else {
      return jni_sys::JNI_ERR;
   };
   // SAFETY: forwarded from the caller.
   unsafe { handed_out(env, (original.attach)(vm, env, args)) }
}

unsafe extern "system" fn attach_as_daemon(
   vm: *mut JavaVM,
   env: *mut *mut c_void,
   args: *mut c_void,
) -> jint {
   let Some((original, _)) = VM_TABLES.get() else {
      return jni_sys::JNI_ERR;
   };
   // SAFETY: forwarded from the caller.
   unsafe { handed_out(env, (original.attach_as_daemon)(vm, env, args)) }
}

unsafe extern "system" fn get_env(vm: *mut JavaVM, env: *mut *mut c_void, version: jint) -> jint {
   let Some((original, _)) = VM_TABLES.get() else {
      return jni_sys::JNI_ERR;
   };
   // SAFETY: forwarded from the caller.
   unsafe { handed_out(env, (original.get_env)(vm, env, version)) }
}
