#!/bin/sh
# Starts a private sshd for the live SSH tests: this user only, key auth,
# 127.0.0.1:PORT, LogLevel VERBOSE (each login logs "Accepted publickey").
#
#   Tools/start-test-sshd.sh DIR PORT [AUTHORIZED_PUBLIC_KEY]
#
# Without a key it creates DIR/identity for the client. Prints the
# PITEX_TEST_SSH_* settings the tests read (sshd log path included); the
# caller adds the client side (_KEY, _KNOWN_HOSTS) when it lives elsewhere.
set -eu
dir=$1 port=$2 key=${3:-}
mkdir -p "$dir"
dir=$(cd "$dir" && pwd -P)
ssh-keygen -q -t ed25519 -N '' -f "$dir/hostkey"
if [ -z "$key" ]; then
	ssh-keygen -q -t ed25519 -N '' -f "$dir/identity"
	key=$dir/identity.pub
fi
cp "$key" "$dir/authorized_keys"
chmod 600 "$dir/authorized_keys"
cat > "$dir/sshd_config" <<EOF
Port $port
ListenAddress 127.0.0.1
HostKey $dir/hostkey
AuthorizedKeysFile $dir/authorized_keys
PidFile $dir/sshd.pid
UsePAM no
StrictModes no
PasswordAuthentication no
KbdInteractiveAuthentication no
PermitRootLogin prohibit-password
LogLevel VERBOSE
EOF
# Privilege separation needs this directory when sshd runs as root.
if [ "$(id -u)" = 0 ]; then mkdir -p /run/sshd; fi
"$(command -v sshd || echo /usr/sbin/sshd)" -f "$dir/sshd_config" -E "$dir/sshd.log"
attempt=0
until ssh-keyscan -p "$port" -t ed25519 127.0.0.1 > "$dir/known_hosts" 2>/dev/null && [ -s "$dir/known_hosts" ]; do
	attempt=$((attempt + 1))
	if [ "$attempt" -ge 20 ]; then cat "$dir/sshd.log" >&2; exit 1; fi
	sleep 0.5
done
echo "PITEX_TEST_SSH_DESTINATION=$(id -un)@127.0.0.1"
echo "PITEX_TEST_SSH_PORT=$port"
echo "PITEX_TEST_SSHD_LOG=$dir/sshd.log"
if [ -f "$dir/identity" ]; then
	echo "PITEX_TEST_SSH_KEY=$dir/identity"
	echo "PITEX_TEST_SSH_KNOWN_HOSTS=$dir/known_hosts"
fi
