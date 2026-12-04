#!/bin/sh
# Rust 版を .app にまとめる。macOS の通知は .app から起動したときだけ届く。
# 出力: terp-rs/target/release/bundle/Jarvis.app（CARGO_TARGET_DIR があればその下。手元の証明書か ad-hoc で署名）
# 表示名は Jarvis。バンドル ID（local.terp.gpui）と実行ファイルの名前（terp）は変えず、macOS の許可と設定を引き継ぐ
# /Applications/Jarvis.app が同じバンドル ID なら、作った版をそこへ写し、出力先の側は消す。旧名の /Applications/terp.app が同じバンドル ID なら、名前を変えてから写す。TERP_INSTALL=0 で写さない
set -eu

ROOT=$(cd "$(dirname "$0")/.." && pwd)
REPO=$(cd "$ROOT/.." && pwd)
# Mac 全体の開発の道具の向け先は変えず、ビルドのときだけ Xcode を使う
export DEVELOPER_DIR="${DEVELOPER_DIR:-/Applications/Xcode.app/Contents/Developer}"
export PATH="$HOME/.cargo/bin:$PATH"

# ビルドの出力先を CARGO_TARGET_DIR で変えているときは、そこから写す
TARGET="${CARGO_TARGET_DIR:-$ROOT/target}"

cargo build --release --manifest-path "$ROOT/Cargo.toml"

APP="$TARGET/release/bundle/Jarvis.app"
VERSION=$(sed -n 's/^version = "\(.*\)"/\1/p' "$ROOT/Cargo.toml" | head -1)
rm -rf "$APP"
mkdir -p "$APP/Contents/MacOS" "$APP/Contents/Resources"
cp "$TARGET/release/terp" "$APP/Contents/MacOS/terp"
cp "$REPO/build/icon.icns" "$APP/Contents/Resources/terp.icns"
cat > "$APP/Contents/Info.plist" <<PLIST
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>CFBundleExecutable</key><string>terp</string>
  <key>CFBundleIdentifier</key><string>${TERP_BUNDLE_ID:-local.terp.gpui}</string>
  <key>CFBundleName</key><string>Jarvis</string>
  <key>CFBundleDisplayName</key><string>Jarvis</string>
  <key>CFBundleIconFile</key><string>terp</string>
  <key>CFBundlePackageType</key><string>APPL</string>
  <key>CFBundleShortVersionString</key><string>$VERSION</string>
  <key>CFBundleVersion</key><string>$VERSION</string>
  <key>LSApplicationCategoryType</key><string>public.app-category.developer-tools</string>
  <key>LSMinimumSystemVersion</key><string>13.0</string>
  <key>NSHighResolutionCapable</key><true/>
  <key>NSSupportsAutomaticGraphicsSwitching</key><true/>
</dict>
</plist>
PLIST
# 手元の署名用の証明書（既定は「terp local signing」）があれば、それで署名する。
# アドホック署名は作り直すたびに別のアプリとみなされ、macOS の許可を毎回求められるため。無ければアドホック署名にする
IDENTITY="${TERP_SIGN_IDENTITY:-terp local signing}"
if security find-identity -p codesigning 2>/dev/null | grep -qF "\"$IDENTITY\""; then
  codesign --force --deep -s "$IDENTITY" "$APP"
else
  echo "署名用の証明書「$IDENTITY」が無いため、アドホック署名にする（作り直すたびに macOS の許可を求められる）" >&2
  codesign --force --deep -s - "$APP"
fi
echo "$APP"

# アプリケーションフォルダへ写す。別の場所に写してから入れ替えるので、動いているアプリは止まらず、次に開いたときから新しい版になる。
# 違うアプリ（Electron 版など）が置いてあるときは、上書きしない
DEST=/Applications/Jarvis.app
OLD_DEST=/Applications/terp.app
bundle_id() { defaults read "$1/Contents/Info.plist" CFBundleIdentifier 2>/dev/null || true; }
# 旧名で入っているときは、名前だけを変える
if [ "${TERP_INSTALL:-1}" = "1" ] && [ ! -e "$DEST" ] && [ -d "$OLD_DEST" ] && [ "$(bundle_id "$OLD_DEST")" = "${TERP_BUNDLE_ID:-local.terp.gpui}" ]; then
  mv "$OLD_DEST" "$DEST"
  echo "名前を変えた: ${OLD_DEST} → ${DEST}"
fi
if [ "${TERP_INSTALL:-1}" = "1" ] && [ -d "$DEST" ]; then
  CURRENT=$(bundle_id "$DEST")
  if [ "$CURRENT" = "${TERP_BUNDLE_ID:-local.terp.gpui}" ]; then
    rm -rf "$DEST.new" "$DEST.old"
    ditto "$APP" "$DEST.new"
    mv "$DEST" "$DEST.old"
    mv "$DEST.new" "$DEST"
    rm -rf "$DEST.old"
    echo "写した: ${DEST}（次に開いたときから新しい版）"
    # 同じ名前とバンドル ID のアプリが2か所にあると、Spotlight や Dock が出力先の側を開くことがある。写した後は出力先の側を消す
    rm -rf "$APP"
  else
    echo "写さない: ${DEST} は Rust 版ではない（${CURRENT}）" >&2
  fi
fi
