#!/usr/bin/env bash
# 仅供隔离测试。只管理本脚本同目录下启动的测试进程。
set -eu
cd -- "$(dirname -- "$0")"
[[ -f .ddns-test && $PWD == */ddns-fixture-* ]] || exit 1
pid=$(cat mainpid)
if [[ $1 == show ]]; then echo "$pid"; exit 0; fi
if [[ $1 == --no-ask-password && $2 == --no-pager ]]; then shift 2; fi
owns_process() {
    [[ $pid =~ ^[0-9]+$ && $pid -gt 1 ]] || return 1
    local path
    path=$(readlink "/proc/$pid/exe") || return 1
    [[ $path == "$PWD/ddns-go" || $path == "$PWD/ddns-go (deleted)" || $path == "$PWD"/.ddns-stage-*/previous ]]
}
case $1 in
is-active) owns_process ;;
stop|restart)
    if owns_process; then
        kill -TERM "$pid"
        for i in {1..100}; do if ! owns_process; then break; fi; sleep .025; done
    fi
    echo 0 >mainpid
    if [[ $1 == restart ]]; then
        if [[ -f fail-once ]]; then
            mv fail-once failed
            printf 'modified: true\n' > config.yaml
            exit 1
        fi
        ./ddns-go -noweb -c config.yaml -dns 127.0.0.1:1 </dev/null >>log 2>&1 &
        echo "$!" >mainpid
    fi ;;
*) exit 1 ;;
esac
