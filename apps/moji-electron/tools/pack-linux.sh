#!/usr/bin/env bash
# 打一个能直接跑的 Linux 便携包：Electron 运行时 + 后端二进制 + 前端 dist + 启动脚本。
# 不依赖 electron-builder / AppImage 工具链（那些留给 CI），产物解开即可运行。
# 用法：./apps/moji-electron/tools/pack-linux.sh
set -eo pipefail

REPO=$(cd "$(dirname "$0")/../../.." && pwd)
APP="$REPO/apps/moji-electron"
VER=$(sed -n 's/^version = "\(.*\)"/\1/p' "$REPO/Cargo.toml" | head -1)
OUT="$REPO/pkg/linux/kuake-studio-$VER-linux-x64"

[ -x "$REPO/target/release/kuake-studio" ] || { echo "先 cargo build --release" >&2; exit 1; }
[ -f "$REPO/frontend/dist/index.html" ] || { echo "先前端 build" >&2; exit 1; }
[ -x "$APP/node_modules/electron/dist/electron" ] || { echo "缺 Electron 运行时（npm i）" >&2; exit 1; }

rm -rf "$OUT"
mkdir -p "$OUT/resources/app/src" "$OUT/dist"

cp -a "$APP/node_modules/electron/dist/." "$OUT/"
cp "$APP/src/"*.js "$OUT/resources/app/src/"
cp "$APP/package.json" "$OUT/resources/app/"
cp "$REPO/target/release/kuake-studio" "$OUT/kuake-studio"
cp -a "$REPO/frontend/dist/." "$OUT/dist/"

cat > "$OUT/run.sh" <<'RUN'
#!/usr/bin/env bash
# 启动器：把后端路径与前端 dist 明确指给 Electron 壳（壳优先读这两个环境变量）
set -eo pipefail
HERE=$(cd "$(dirname "$0")" && pwd)
export MOJI_BACKEND="$HERE/kuake-studio"
export KUAKE_STUDIO_DIST="$HERE/dist"
exec "$HERE/electron" "$HERE/resources/app" "$@"
RUN
chmod +x "$OUT/run.sh" "$OUT/electron"

tar -C "$(dirname "$OUT")" -czf "$OUT.tar.gz" "$(basename "$OUT")"
echo "[pack] $OUT"
echo "[pack] $OUT.tar.gz ($(du -h "$OUT.tar.gz" | cut -f1))"
