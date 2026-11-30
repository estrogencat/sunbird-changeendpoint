if (phoenix.ui.ignoreBuildExpiry) {
  phoenix.ui.ignoreBuildExpiry();
} else {
  phoenix.log.warn("the build expiry can't be turned off on this build of Phoenix");
}
