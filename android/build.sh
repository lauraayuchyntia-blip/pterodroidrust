#!/usr/bin/env bash
set -euo pipefail
BT=$(ls -d "$ANDROID_HOME"/build-tools/* | sort -V | tail -1)
JAR=$(ls "$ANDROID_HOME"/platforms/*/android.jar | sort -V | tail -1)
rm -rf out; mkdir -p out/classes out/pkg
REPO=https://packages.termux.dev/apt/termux-main
# opensrv-mysql 0.7.0 tidak bisa di-compile untuk 32-bit: ubah satu baris setelah diunduh
cargo fetch
F=$(ls "${CARGO_HOME:-$HOME/.cargo}"/registry/src/*/opensrv-mysql-0.7.0/src/commands.rs)
sed -i 's/take(size)(i)?/take(size as usize)(i)?/' $F
grep -q 'take(size as usize)' $F
for pair in aarch64:arm64-v8a:aarch64-linux-android arm:armeabi-v7a:armv7-linux-androideabi; do
  IFS=: read -r T ABI RUST <<< "$pair"
  L=out/pkg/lib/$ABI; D=out/deb-$T; mkdir -p "$L" "$D"
  curl -fsSL "$REPO/dists/stable/main/binary-$T/Packages" -o "$D/Packages"
  for p in proot libtalloc libandroid-shmem; do
    F=$(awk -v p="$p" '$1=="Package:"{n=$2} $1=="Filename:"&&n==p{print $2; exit}' "$D/Packages")
    curl -fsSL "$REPO/$F" -o "$D/$p.deb"; dpkg-deb -x "$D/$p.deb" "$D/root"
  done
  U=$D/root/data/data/com.termux/files/usr
  cp "$U/bin/proot" "$L/libproot.so"
  cp "$U/libexec/proot/loader" "$L/libloader.so"
  cp -L "$U/lib/libtalloc.so.2" "$L/libtalloc.so"
  cp "$U/lib/libandroid-shmem.so" "$L/"
  cargo ndk -t "$ABI" --platform 26 build --release
  cp "target/$RUST/release/ptero-core" "$L/libpanel.so"
done
javac --release 8 -classpath "$JAR" -d out/classes android/java/id/ptero/*.java
"$BT/d8" --min-api 26 --lib "$JAR" --output out/pkg out/classes/id/ptero/*.class
"$BT/aapt2" link -I "$JAR" --manifest android/AndroidManifest.xml -o out/base.apk
(cd out/pkg && zip -qr ../base.apk classes.dex lib)
"$BT/zipalign" -f -p 4 out/base.apk out/aligned.apk
[ -f debug.keystore ] || keytool -genkeypair -keystore debug.keystore -storepass android -keypass android -alias k -keyalg RSA -validity 10000 -dname CN=ptero
"$BT/apksigner" sign --ks debug.keystore --ks-pass pass:android --out out/ptero.apk out/aligned.apk
