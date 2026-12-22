#!/system/bin/sh
# KernelSU / Magisk 开机自启脚本
# 用法：把这个文件放到 /data/adb/service.d/tgdl.sh，然后 chmod 755
# 二进制和配置放在 /data/local/tmp/tgdl/（tgdl、config.json、session.json）

TGDL_DIR=/data/local/tmp/tgdl
cd "$TGDL_DIR" || exit 0
[ -x ./tgdl ] || exit 0

i=0
while [ "$(getprop sys.boot_completed)" != "1" ] && [ $i -lt 60 ]; do
  sleep 2
  i=$((i + 1))
done
sleep 15

# 防止重复启动
if pgrep -f "$TGDL_DIR/tgdl run" >/dev/null 2>&1; then exit 0; fi

nohup ./tgdl run >> "$TGDL_DIR/tgdl.log" 2>&1 &
