#!/bin/bash
# 生成项目自建的代码签名证书，导入登录钥匙串并信任用于代码签名。用法：mac-selfsign-setup.sh [--export <目录>]
# 已存在同名有效身份时直接打印结果，不重复生成；此时再给 --export 以退出码 1 结束，因为私钥只能在生成时导出。
# --export：把导入钥匙串的同一个 p12 写到 <目录>/<身份名>.p12，随机密码写到同目录的 .p12.password（目录 700、文件 600），
#   供发布工作流与换机时使用；两个文件任一已存在时不覆盖，以退出码 1 结束。先写导出再导入：
#   导入失败时删除本次写出的文件，钥匙串里没有新身份，可以直接重试；导入成功后导出文件即保留，
#   之后的信任设置失败或被取消时，身份已在钥匙串里，按提示手动设为信任即可，不要重跑生成新身份。
# 导入与信任时 macOS 会弹窗要求输入登录密码（用户操作）。
set -euo pipefail
cd "$(dirname "$0")/.."
source scripts/app.env
KEYCHAIN="$HOME/Library/Keychains/login.keychain-db"
OPENSSL=/usr/bin/openssl   # 系统 LibreSSL；其导出的 p12 能被 security import 识别
EXPORT=""
if [ $# -gt 0 ]; then
  [ "$1" = "--export" ] && [ $# -eq 2 ] || { echo "usage: mac-selfsign-setup.sh [--export <dir>]" >&2; exit 2; }
  EXPORT="$2"
fi
P12_NAME="${SIGN_IDENTITY// /-}.p12"
if [ -n "$EXPORT" ]; then
  for f in "$EXPORT/$P12_NAME" "$EXPORT/$P12_NAME.password"; do
    [ ! -e "$f" ] || { echo "error: $f 已存在，不覆盖" >&2; exit 1; }
  done
fi

if security find-identity -p codesigning -v "$KEYCHAIN" | grep -q "\"$SIGN_IDENTITY\""; then
  security find-identity -p codesigning -v "$KEYCHAIN"
  [ -z "$EXPORT" ] || { echo "error: 身份已存在，无法再导出私钥" >&2; exit 1; }
  exit 0
fi
if [ -n "$EXPORT" ]; then
  mkdir -p "$EXPORT"
  chmod 700 "$EXPORT"
fi

WORK="$(mktemp -d)"
EXPORTED=""
trap 'rm -rf "$WORK"; [ -z "$EXPORTED" ] || rm -f "$EXPORTED" "$EXPORTED.password"' EXIT
chmod 700 "$WORK"
cat > "$WORK/req.cnf" <<CNF
[req]
distinguished_name = dn
x509_extensions = ext
prompt = no
[dn]
CN = $SIGN_IDENTITY
[ext]
basicConstraints = critical, CA:false
keyUsage = critical, digitalSignature
extendedKeyUsage = critical, codeSigning
CNF
"$OPENSSL" req -x509 -newkey rsa:2048 -nodes -days 3650 -config "$WORK/req.cnf" \
  -keyout "$WORK/key.pem" -out "$WORK/cert.pem" 2>/dev/null
PASS="$("$OPENSSL" rand -hex 16)"   # 不用 tr|head：pipefail 下 tr 收到 SIGPIPE 会让脚本中止
"$OPENSSL" pkcs12 -export -inkey "$WORK/key.pem" -in "$WORK/cert.pem" \
  -name "$SIGN_IDENTITY" -out "$WORK/id.p12" -passout "pass:$PASS"
if [ -n "$EXPORT" ]; then
  # 只新建、不覆盖；导入成功前一直登记为本次写出，失败时由 trap 删除。密码只写文件，不打印。
  EXPORTED="$EXPORT/$P12_NAME"
  (umask 077 && set -C && cat "$WORK/id.p12" > "$EXPORTED" && printf '%s' "$PASS" > "$EXPORTED.password")
fi
security import "$WORK/id.p12" -k "$KEYCHAIN" -P "$PASS" -T /usr/bin/codesign
# 导入成功后导出文件就是钥匙串里这份身份的唯一备份，不再删除。
EXPORTED=""
[ -z "$EXPORT" ] || echo "exported: $EXPORT/${P12_NAME}（密码在同目录的 ${P12_NAME}.password）"
security add-trusted-cert -p codeSign -k "$KEYCHAIN" "$WORK/cert.pem" || {
  echo "error: 身份已导入钥匙串，但信任设置失败或被取消。请在“钥匙串访问”里打开证书 ${SIGN_IDENTITY}，把“代码签名”设为“始终信任”；不要重跑本脚本，否则会生成第二个同名身份" >&2
  exit 1
}
security find-identity -p codesigning -v "$KEYCHAIN"
