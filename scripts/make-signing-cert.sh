#!/bin/sh
# Create, once, the certificate that signs Docket.app ("Docket Code Signing",
# self-signed, valid 20 years) in your login keychain.
#
# Why: macOS remembers "Always Allow" for the Keychain by the app's signature.
# Signed without a certificate, every new build looks like another app and
# macOS asks again; signed with the same certificate, it does not.
#
# Usage:  scripts/make-signing-cert.sh            (login keychain)
#         scripts/make-signing-cert.sh <keychain> (another keychain, for trying it out)
# Keep the certificate: a new one makes macOS ask once more. To move it to
# another Mac, export "Docket Code Signing" from Keychain Access (.p12).
set -e
NAME="Docket Code Signing"
KEYCHAIN="${1:-$HOME/Library/Keychains/login.keychain-db}"
if security find-certificate -c "$NAME" "$KEYCHAIN" >/dev/null 2>&1; then
  echo "“${NAME}” is already in $KEYCHAIN: nothing to do."
  exit 0
fi
OPENSSL=/usr/bin/openssl # macOS's own: its .p12 files are the ones `security import` reads
DIR=$(mktemp -d)
trap 'rm -rf "$DIR"' EXIT
cat > "$DIR/cert.cnf" <<EOF
[req]
distinguished_name = dn
x509_extensions = ext
prompt = no
[dn]
CN = $NAME
[ext]
basicConstraints = critical, CA:false
keyUsage = critical, digitalSignature
extendedKeyUsage = critical, codeSigning
EOF
"$OPENSSL" req -x509 -newkey rsa:2048 -nodes -days 7300 -config "$DIR/cert.cnf" \
  -keyout "$DIR/key.pem" -out "$DIR/cert.pem" 2>/dev/null
PASS=$(LC_ALL=C tr -dc 'A-Za-z0-9' </dev/urandom | head -c 24)
"$OPENSSL" pkcs12 -export -inkey "$DIR/key.pem" -in "$DIR/cert.pem" -name "$NAME" \
  -passout "pass:$PASS" -out "$DIR/docket.p12"
# Only codesign may use the key without asking.
security import "$DIR/docket.p12" -k "$KEYCHAIN" -P "$PASS" -T /usr/bin/codesign >/dev/null
echo "Created “${NAME}” in $KEYCHAIN."
echo "Docket's build script now signs with it (scripts/build-app.sh)."
