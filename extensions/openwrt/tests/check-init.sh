#!/bin/sh
# Source functions ONLY. This harness never calls rc.common, ubus, procd, or a gateway.
set -u
. "$1" || exit 2
scenario=$2
base=$(pwd)
UCI_FILE=$base/config
ENV_FILE=$base/credentials.fixture
PROG=$base/program.fixture
UI=$base/ui
mkdir "$UI" "$base/leaf" || exit 2
printf 'fixture\n' > "$UCI_FILE"
printf 'fixture\n' > "$UI/index.html"
printf 'fixture\n' > "$UI/login.html"
printf '#!/bin/sh\nexit 77\n' > "$PROG"
chmod 755 "$PROG"
opened=0; closed=0; as_user=; as_group=; seen_host=; seen_auth=; seen_panel=; no_bypass=; prepared=0
logger() { :; }
sleep() { :; }
is_mounted() { return 1; }
stat() {
    case "$2" in
        %u) printf '0\n' ;;
        %a) printf '755\n' ;;
        %u:%g:%a)
            if [ "$3" = "$UCI_FILE" ]; then printf '0:0:600\n'
            else case "$scenario" in owner-bad) printf '0:0:700\n' ;; mode-bad) printf '812:813:755\n' ;; *) printf '812:813:700\n' ;; esac; fi ;;
        %u:%g:%a:%h) if [ "$scenario" = secret-mode ]; then printf '0:0:644:1\n'; else printf '0:0:600:1\n'; fi ;;
        %s) printf '120\n' ;;
        *) return 1 ;;
    esac
}
id() {
    case "$1" in
        -u) if [ "$scenario" = root-id ]; then printf '0\n'; else printf '812\n'; fi ;;
        -g) printf '813\n' ;;
        -gn) printf 'agent2api\n' ;;
        *) return 1 ;;
    esac
}
config_load() { return 0; }
config_get_bool() { if [ "$scenario" = disabled ]; then enabled=0; else enabled=1; fi; }
config_get() {
    local z
    z=$4
    case "$scenario:$3" in
        remote-absent:host|remote-ok:host) z=192.0.2.10 ;; # TEST-NET, never used for a connection.
        remote-ok:panel_port) z=4506 ;;
        mount-missing:data_mount) z=/mnt/fixture ;;
        mount-missing:data_dir) z=/mnt/fixture/agent2api ;;
    esac
    IFS= read -r "$1" <<EOF
$z
EOF
}
procd_open_instance() { opened=$((opened + 1)); }
procd_close_instance() { closed=$((closed + 1)); }
procd_set_param() {
    local k x
    k=$1; shift
    case "$k" in
        user) as_user=$1 ;;
        group) as_group=$1 ;;
        env)
            for x do case "$x" in
                AGENT2API_HOST=*) seen_host=${x#*=} ;;
                'AGENT2API_ADMIN_PASSWORD=fixture text contains = and $ literally') seen_auth=1 ;;
                AGENT2API_PANEL_PORT=*) seen_panel=${x#*=} ;;
                AGENT2API_ALLOW_NO_KEY=0) no_bypass=1 ;;
            esac; done ;;
    esac
}
case "$scenario" in
    owner-good) private_leaf "$base/leaf" 812 813; exit $? ;;
    owner-bad|mode-bad) ! private_leaf "$base/leaf" 812 813; exit $? ;;
    root-id) ! service_ids; exit $? ;;
    remote-ok|secret-mode)
        printf '%s\n' 'AGENT2API_ADMIN_USER=fixture' 'AGENT2API_ADMIN_PASSWORD=fixture text contains = and $ literally' > "$ENV_FILE" ;;
esac
# In start_service tests no device data directory is created, chowned, or inspected.
prepare_data() { prepared=1; return 0; }
case "$scenario" in
    disabled) start_service && [ "$opened:$prepared" = '0:0' ] ;;
    remote-absent|secret-mode|mount-missing) ! start_service && [ "$opened:$prepared" = '0:0' ] ;;
    loopback) start_service && [ "$opened:$closed:$prepared:$as_user:$as_group:$seen_host:$no_bypass" = '1:1:1:agent2api:agent2api:127.0.0.1:1' ] ;;
    remote-ok) start_service && [ "$opened:$closed:$as_user:$as_group:$seen_auth:$seen_panel" = '1:1:agent2api:agent2api:1:4506' ] ;;
    *) exit 2 ;;
esac
