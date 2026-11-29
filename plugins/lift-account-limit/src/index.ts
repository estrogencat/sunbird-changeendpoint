if (phoenix.ui.liftAccountLimit) {
  phoenix.ui.liftAccountLimit();
} else {
  phoenix.log.warn("the account limit can't be lifted on this build of Phoenix");
}
