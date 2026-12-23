#!/usr/bin/env bash
# Runs the tests that need real servers: starts throwaway ones in containers,
# on loopback only, and stops them afterwards.
#
#   scripts/test-live.sh [matrix] [oauth] [xmpp] [omemo] [-- TEST_ARGS...]
#
# Without names, all of them run. What follows `--` goes to the test programs,
# such as part of a test's name. Needs Podman (or Docker, or whatever PODMAN
# says, options included), curl and openssl, and for the tests against
# python-omemo either python3 with venv or ANEMO_OMEMO_PYTHON, a Python that
# has slixmpp-omemo, oldmemo[xml] and twomemo[xml].
#
# ANEMO_LIVE_DIR keeps the servers' files and logs there rather than in a
# temporary folder. ANEMO_TEST_XMPP picks another way to the XMPP server:
# xmpps://127.0.0.1:5223, wss://localhost:5443/ws or https://localhost:5443/bosh.
set -euo pipefail
cd "$(dirname "$0")/.."

SYNAPSE=docker.io/matrixdotorg/synapse:v1.167.0
MAS=ghcr.io/element-hq/matrix-authentication-service:1.31.0
POSTGRES=docker.io/library/postgres:17-alpine
EJABBERD=docker.io/ejabberd/ecs:26.09
PASSWORD=anemo-test-password

suites=()
while [ $# -gt 0 ]; do
  case $1 in
    matrix | oauth | xmpp | omemo) suites+=("$1") ;;
    --) shift; break ;;
    *) sed -n '2,17s/^# \{0,1\}//p' "$0" >&2; exit 2 ;;
  esac
  shift
done
[ ${#suites[@]} -gt 0 ] || suites=(matrix oauth xmpp omemo)
wanted() { [[ " ${suites[*]} " == *" $1 "* ]]; }

if [ -z "${PODMAN:-}" ]; then
  PODMAN=$(command -v podman || command -v docker) || {
    echo "needs podman or docker" >&2
    exit 1
  }
fi
read -ra podman <<<"$PODMAN"

if [ -n "${ANEMO_LIVE_DIR:-}" ]; then
  mkdir -p "$ANEMO_LIVE_DIR"
  dir=$(realpath "$ANEMO_LIVE_DIR")
else
  dir=$(mktemp -d)
fi
started=()
stop() {
  local name
  for name in "${started[@]}"; do
    "${podman[@]}" logs "$name" >"$dir/$name.log" 2>&1 || true
    "${podman[@]}" rm -f "$name" >/dev/null 2>&1 || true
  done
  [ -n "${ANEMO_LIVE_DIR:-}" ] || rm -rf "$dir"
}
trap stop EXIT

# Containers share the machine's network, so that servers and tests find each
# other at the same loopback addresses.
start() {
  local name=anemo-live-$1
  shift
  "${podman[@]}" run -d --name "$name" --network host "$@" >/dev/null
  started+=("$name")
}

# Fails now rather than testing someone else's server.
free() {
  local port
  for port in "$@"; do
    if (exec 3<>"/dev/tcp/127.0.0.1/$port") 2>/dev/null; then
      echo "port $port is in use, which the test servers need" >&2
      exit 1
    fi
  done
}

wait_for() {
  local what=$1
  shift
  for _ in $(seq 120); do
    "$@" >/dev/null 2>&1 && return
    sleep 1
  done
  echo "$what did not start:" >&2
  "${podman[@]}" logs --tail 40 "anemo-live-$what" >&2 || true
  exit 1
}

secret() { openssl rand -hex 32; }

# A Synapse at http://localhost:PORT, whose config ends with standard input.
synapse() {
  local name=$1 port=$2 home=$dir/$1 more
  more=$(cat)
  mkdir -p "$home"
  # The container's user is not ours.
  chmod 777 "$home"
  cat >"$home/homeserver.yaml" <<YAML
server_name: localhost
pid_file: /data/homeserver.pid
# No public_baseurl: Synapse would send clients there at sign-in, past the
# proxy that some tests put before it.
listeners:
  - port: $port
    type: http
    tls: false
    bind_addresses: ["127.0.0.1", "::1"]
    resources: [{names: [client, federation]}]
database:
  name: sqlite3
  args: {database: /data/homeserver.db}
media_store_path: /data/media
signing_key_path: /data/signing.key
trusted_key_servers: []
report_stats: false
registration_shared_secret: $(secret)
macaroon_secret_key: $(secret)
form_secret: $(secret)
# The push test's gateway is on this machine.
ip_range_whitelist: ["127.0.0.0/8"]
presence: {enabled: true}
user_directory: {enabled: true, search_all_users: true}
room_list_publication_rules: [{action: allow}]
alias_creation_rules: [{action: allow}]
# The tests do in seconds what people do in days.
rc_message: &fast {per_second: 1000, burst_count: 1000}
rc_registration: *fast
rc_login: {address: *fast, account: *fast, failed_attempts: *fast}
rc_joins: {local: *fast, remote: *fast}
rc_joins_per_room: *fast
rc_invites: {per_room: *fast, per_user: *fast, per_issuer: *fast}
rc_room_creation: *fast
rc_admin_redaction: *fast
$more
YAML
  start "$name" -v "$home:/data:z" --entrypoint python "$SYNAPSE" -c '
import subprocess, sys
run = [sys.executable, "-m", "synapse.app.homeserver", "-c", "/data/homeserver.yaml"]
subprocess.run(run + ["--generate-keys"], check=True)
sys.exit(subprocess.run(run).returncode)'
}

start_matrix() {
  free 8008
  synapse synapse 8008 <<YAML
enable_registration: true
enable_registration_without_verification: true
# Following threads.
experimental_features: {msc4306_enabled: true}
# The test that links an email address takes its mail.
email: {smtp_host: 127.0.0.1, smtp_port: 8025, notif_from: "Synapse <synapse@example.org>"}
YAML
  wait_for synapse curl -fsS http://localhost:8008/_matrix/client/versions
  export ANEMO_TEST_HOMESERVER=http://localhost:8008
}

start_oauth() {
  free 8018 8080 5433
  local shared
  shared=$(secret)
  start postgres -e POSTGRES_PASSWORD="$PASSWORD" -e PGPORT=5433 \
    "$POSTGRES" -c listen_addresses=localhost
  # Its first start sets the database up, listening on no port meanwhile.
  wait_for postgres "${podman[@]}" exec anemo-live-postgres pg_isready -h localhost
  cat >"$dir/mas.yaml" <<YAML
http:
  public_base: http://localhost:8080/
  issuer: http://localhost:8080/
  listeners:
    - name: web
      resources:
        - name: discovery
        - name: human
        - name: oauth
        - name: compat
        - name: graphql
        - name: assets
      binds: [{address: "127.0.0.1:8080"}, {address: "[::1]:8080"}]
database:
  uri: postgresql://postgres:$PASSWORD@localhost:5433/postgres
secrets:
  encryption: $(secret)
  keys:
    - kid: test
      key: |
$(openssl genrsa 2048 2>/dev/null | sed 's/^/        /')
passwords:
  enabled: true
  schemes: [{version: 1, algorithm: argon2id}]
matrix:
  kind: synapse
  homeserver: localhost
  endpoint: http://localhost:8018/
  secret: $shared
rate_limiting:
  login:
    per_ip: {burst: 100, per_second: 10}
    per_account: {burst: 100, per_second: 10}
experimental:
  # Runs out during the refresh test.
  access_token_ttl: 60
YAML
  chmod 644 "$dir/mas.yaml"
  start mas -v "$dir/mas.yaml:/config.yaml:ro,z" -e MAS_CONFIG=/config.yaml "$MAS" server
  wait_for mas curl -fsS http://localhost:8080/.well-known/openid-configuration
  synapse synapse-oauth 8018 <<YAML
enable_registration: false
matrix_authentication_service:
  enabled: true
  endpoint: http://localhost:8080/
  secret: $shared
# Signing in other devices with a QR code, whose secure channel is at an
# address made from the public one.
experimental_features: {msc4108_enabled: true}
public_baseurl: http://localhost:8018/
YAML
  wait_for synapse-oauth curl -fsS http://localhost:8018/_matrix/client/versions
  "${podman[@]}" exec anemo-live-mas mas-cli manage register-user --yes \
    -p "$PASSWORD" oidcuser >/dev/null
  export ANEMO_TEST_OAUTH_HOMESERVER=http://localhost:8018
}

start_xmpp() {
  free 5222 5223 5443 5347
  # A certificate authority for one server. Python's ssl wants the key usage
  # and identifiers.
  (
    umask 077
    cd "$dir"
    openssl req -x509 -newkey rsa:2048 -nodes -days 2 -subj "/CN=Anemo test CA" \
      -keyout ca.key -out ca.pem \
      -addext "basicConstraints=critical,CA:TRUE" -addext "keyUsage=critical,keyCertSign"
    openssl req -newkey rsa:2048 -nodes -subj /CN=localhost -keyout server.key -out server.csr
    openssl x509 -req -in server.csr -CA ca.pem -CAkey ca.key -CAcreateserial -days 2 \
      -out server.crt -extfile /dev/stdin <<<'subjectAltName=DNS:localhost,DNS:*.localhost,DNS:plain.localhost,IP:127.0.0.1
extendedKeyUsage=serverAuth
subjectKeyIdentifier=hash
authorityKeyIdentifier=keyid'
    cat server.crt server.key >server.pem
    # Read by the container's user, which is not ours.
    chmod 644 server.pem
  ) >/dev/null 2>&1
  start ejabberd \
    -v "$PWD/crates/anemo-xmpp/tests/ejabberd.yml:/home/ejabberd/conf/ejabberd.yml:ro,z" \
    -v "$dir/server.pem:/home/ejabberd/conf/server.pem:ro,z" "$EJABBERD"
  wait_for ejabberd curl -fsS --cacert "$dir/ca.pem" https://localhost:5443/.well-known/host-meta
  export SSL_CERT_FILE=$dir/ca.pem
  export ANEMO_TEST_XMPP=${ANEMO_TEST_XMPP:-127.0.0.1:5222}
}

# python-omemo, the other implementation the OMEMO tests talk to.
prepare_python() {
  [ -z "${ANEMO_OMEMO_PYTHON:-}" ] || return 0
  python3 -m venv "$dir/python"
  "$dir/python/bin/pip" install -q 'slixmpp-omemo>=2,<3' 'oldmemo[xml]' 'twomemo[xml]' || {
    echo "python-omemo does not install in $(python3 --version). XEdDSA, which it needs," \
      "has ready builds only for some versions: set ANEMO_OMEMO_PYTHON to one that works." >&2
    exit 1
  }
  export ANEMO_OMEMO_PYTHON=$dir/python/bin/python
}

# Downloads trust the usual authorities, not only the test's: before servers.
cargo fetch --locked
if wanted xmpp || wanted omemo; then prepare_python; fi
if wanted matrix || wanted oauth; then start_matrix; fi
if wanted oauth; then start_oauth; fi
if wanted xmpp; then start_xmpp; fi

failed=()
run() {
  local suite=$1
  shift
  echo "== $suite"
  cargo test --locked "$@" || failed+=("$suite")
}
if wanted omemo; then
  run omemo -p anemo-omemo --test interop -- --ignored "$@"
fi
if wanted matrix; then
  run matrix -p anemo-matrix --test e2ee -- --ignored "$@"
fi
if wanted oauth; then
  run oauth -p anemo-matrix --test oauth -- --ignored "$@"
fi
if wanted xmpp; then
  run xmpp -p anemo-xmpp --lib --test xmpp_live -- --ignored "$@"
fi
if [ ${#failed[@]} -gt 0 ]; then
  echo "failed: ${failed[*]}" >&2
  exit 1
fi
