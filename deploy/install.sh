#!/bin/sh
# tgdl 一键安装脚本（ARM Linux，需 root）
# 用法：把本目录整个拷到设备上，然后 `sh install.sh`
set -e
DIR=$(cd "$(dirname "$0")" && pwd)
PREFIX=/opt/tgdl

mkdir -p "$PREFIX"
cp "$DIR/tgdl-aarch64-musl" "$PREFIX/tgdl"
chmod 755 "$PREFIX/tgdl"

# session.json：已登录的授权 key（256 字节 auth_key），等价于「登录态」
if [ ! -f "$PREFIX/session.json" ]; then
  cp "$DIR/session.json" "$PREFIX/session.json"
  chmod 600 "$PREFIX/session.json"
fi

# config.json：只补缺失字段，不覆盖已有改动
if [ ! -f "$PREFIX/config.json" ]; then
  cp "$DIR/config.json" "$PREFIX/config.json"
fi

cp "$DIR/tgdl.service" /etc/systemd/system/tgdl.service
systemctl daemon-reload
systemctl enable --now tgdl

echo "已安装。"
echo "  systemctl status tgdl"
echo "  journalctl -u tgdl -f"
echo "  tail -f $PREFIX/tgdl.log"
