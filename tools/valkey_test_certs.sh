#!/usr/bin/env bash
# A throwaway certificate authority and a server certificate for 127.0.0.1 and localhost,
# for the response cache's test against a Valkey over TLS (0057 A20):
#
#   tools/valkey_test_certs.sh DIR     # writes DIR/ca.crt, DIR/server.crt, DIR/server.key
#
# tools/dev_env.sh and CI run it; nothing it writes is a secret worth keeping.
set -euo pipefail
dir="${1:?usage: valkey_test_certs.sh DIR}"
mkdir -p "$dir"
cd "$dir"
openssl req -x509 -newkey rsa:2048 -nodes -keyout ca.key -out ca.crt -days 30 \
	-subj "/CN=Triplespace test authority" 2>/dev/null
openssl req -newkey rsa:2048 -nodes -keyout server.key -out server.csr \
	-subj "/CN=localhost" 2>/dev/null
printf 'subjectAltName=DNS:localhost,IP:127.0.0.1\n' >san.ext
openssl x509 -req -in server.csr -CA ca.crt -CAkey ca.key -CAcreateserial \
	-out server.crt -days 30 -extfile san.ext 2>/dev/null
chmod 644 server.key
echo "wrote $dir/ca.crt, server.crt and server.key"
