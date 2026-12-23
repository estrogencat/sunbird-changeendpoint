#!/bin/sh
# compiles the Java that goes into the app to ../sunbird.dex
# usage: ANDROID_HOME=<sdk with build-tools and a platform> sh build.sh
set -e
cd "$(dirname "$0")"
tools=$(ls -d "$ANDROID_HOME"/build-tools/* | tail -n 1)
jar=$(ls -d "$ANDROID_HOME"/platforms/* | tail -n 1)/android.jar
rm -rf out && mkdir out
javac -Xlint:-options -source 8 -target 8 -classpath "$jar" -d out com/estrogencat/sunbird/*.java
java -cp "$tools/lib/d8.jar" com.android.tools.r8.D8 --release --min-api 24 --lib "$jar" --output out \
   out/com/estrogencat/sunbird/*.class
mv out/classes.dex ../sunbird.dex
rm -rf out
