#!/bin/bash

set -e

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
RULES_DIR="${SCRIPT_DIR}/rules"
PROJECT_DIR="$(cd "$SCRIPT_DIR/.." && pwd)"
RESULTS_DIR="${SCRIPT_DIR}/.test_results"
AUTO_RESULTS_DIR="false"
source "$SCRIPT_DIR/test_utils/process.sh"

GREEN='\033[0;32m'
RED='\033[0;31m'
YELLOW='\033[1;33m'
BLUE='\033[0;34m'
CYAN='\033[0;36m'
NC='\033[0m'

header() { echo -e "\n${CYAN}══════════════════════════════════════════════════════════════${NC}"; echo -e "${CYAN}  $1${NC}"; echo -e "${CYAN}══════════════════════════════════════════════════════════════${NC}\n"; }
info() { echo -e "${BLUE}ℹ${NC} $1"; }
warn() { echo -e "${YELLOW}⚠${NC} $1"; }

truthy() {
    local value="${1:-}"
    value="$(printf '%s' "$value" | tr '[:upper:]' '[:lower:]')"
    [[ "$value" == "1" || "$value" == "true" || "$value" == "yes" || "$value" == "on" ]]
}

sleep_seconds() {
    # Cross-platform fractional sleep helper.
    # - Prefer native `sleep`.
    # - Fall back to Python to support environments where `sleep 0.1` is not supported.
    local secs="${1:-}"
    [[ -n "${secs:-}" ]] || return 0

    if sleep "$secs" 2>/dev/null; then
        return 0
    fi

    local py
    py="$(python3_cmd 2>/dev/null || true)"
    if [[ -z "${py:-}" ]]; then
        # Last resort: best-effort integer sleep.
        sleep 1 2>/dev/null || true
        return 0
    fi

    "$py" - "$secs" <<'PY'
import sys
import time

try:
    time.sleep(float(sys.argv[1]))
except Exception:
    time.sleep(1)
PY
}

wait_for_pid_exit_bounded() {
    local pid="$1"
    local timeout_secs="${2:-5}"
    local start_secs="$SECONDS"

    while kill -0 "$pid" 2>/dev/null; do
        if [[ $((SECONDS - start_secs)) -ge "$timeout_secs" ]]; then
            return 1
        fi
        sleep_seconds 0.1
    done

    return 0
}

usage() {
    echo "用法: $0 [选项]"
    echo ""
    echo "并行执行端到端测试，共享 mock 服务器，每个测试使用独立的代理端口和数据目录。"
    echo ""
    echo "选项:"
    echo "  -h, --help         显示帮助信息"
    echo "  -j, --jobs N       并行任务数 (默认: CPU 核心数)"
    echo "  -c, --category CAT 只运行指定分类的测试"
    echo "  --no-build         跳过编译步骤"
    echo "  --base-port PORT   起始端口号 (默认: 自动分配)"
    echo "  --shard N/M        只运行第 N 个分片 (1-indexed)"
    echo "  -v, --verbose      详细输出"
    echo ""
    echo "示例:"
    echo "  $0                     # 使用默认并行度运行所有测试"
    echo "  $0 -j 4                # 使用 4 个并行任务"
    echo "  $0 -c forwarding       # 只运行转发测试"
    exit 0
}

alloc_unique_port() {
    local used_csv="$1"
    local attempt=0
    while [[ $attempt -lt 50 ]]; do
        local port
        port="$(allocate_free_port)"
        if [[ ",${used_csv}," != *",${port},"* ]]; then
            printf '%s\n' "$port"
            return 0
        fi
        attempt=$((attempt + 1))
    done
    return 1
}

wait_for_mock_servers_ready() {
    local timeout_secs="${1:-60}"

    wait_for_http_ready "http://127.0.0.1:${ECHO_HTTP_PORT}/health" "$timeout_secs" 0.2 || return 1

    local start_ts
    start_ts="$(date +%s)"
    while true; do
        if curl -skf --connect-timeout 2 --max-time 5 "https://127.0.0.1:${ECHO_HTTPS_PORT}/health" >/dev/null 2>&1; then
            break
        fi
        local now_ts
        now_ts="$(date +%s)"
        if (( now_ts - start_ts >= timeout_secs )); then
            return 1
        fi
        sleep 0.2
    done

    wait_for_http_ready "http://127.0.0.1:${ECHO_SSE_PORT}/health" "$timeout_secs" 0.2 || return 1
    wait_for_http_ready "http://127.0.0.1:${ECHO_PROXY_PORT}/health" "$timeout_secs" 0.2 || return 1

    start_ts="$(date +%s)"
    while true; do
        if is_ws_echo_ready && is_wss_echo_ready; then
            # Small extra grace period to ensure background logging doesn't overlap
            # if multiple shells are polling the same file.
            sleep 0.5
            return 0
        fi
        local now_ts
        now_ts="$(date +%s)"
        if (( now_ts - start_ts >= timeout_secs )); then
            return 1
        fi
        sleep 0.5
    done
}

detect_cpu_count() {
    if command -v nproc >/dev/null 2>&1; then
        nproc
    elif command -v sysctl >/dev/null 2>&1; then
        sysctl -n hw.ncpu
    else
        echo 4
    fi
}

ensure_cargo_on_path() {
    if command -v cargo >/dev/null 2>&1; then
        return 0
    fi

    if [[ -x "${HOME}/.cargo/bin/cargo" ]]; then
        export PATH="${HOME}/.cargo/bin:${PATH}"
    fi
}

resolve_bifrost_release_bin() {
    if [[ -n "${BIFROST_BIN:-}" && -x "$BIFROST_BIN" ]]; then
        printf '%s\n' "$BIFROST_BIN"
        return 0
    fi
    local release_dir="${PROJECT_DIR}/target/release"
    local unix_bin="${release_dir}/bifrost"
    local windows_bin="${release_dir}/bifrost.exe"

    if [[ -x "$unix_bin" ]]; then
        printf '%s\n' "$unix_bin"
        return 0
    fi

    if [[ -f "$windows_bin" ]]; then
        printf '%s\n' "$windows_bin"
        return 0
    fi

    return 1
}

FIXTURE_ONLY_RULES=(
    "comprehensive_test.txt"
    "admin_api/create_proxy_rule.txt"
    "admin_api/list_contains_created_rule.txt"
    "admin_api/rule_count_multiline.txt"
    "admin_api/update_mock_file_rule.txt"
    "advanced/body_replace.txt"
    "advanced/body_size_strategy.txt"
    "advanced/header_replace.txt"
    "advanced/large_body.txt"
    "devtools/page_bridge_basic.txt"
    "devtools/page_bridge_control.txt"
    "devtools/page_bridge_control_allowlist.txt"
    "devtools/page_bridge_deny.txt"
    "forwarding/admin_same_port.txt"
    "forwarding/automatic_proxy_recovery.txt"
    "forwarding/encrypted_upstream.txt"
    # test_listener_routing.py supplies ephemeral ports, node profiles and live bindings.
    "forwarding/listener_routing.txt"
    "forwarding/effective_rewrite.txt"
    "forwarding/live_selection.txt"
    # Dynamic ports and handshake assertions belong to test_route_continuity.py.
    "forwarding/route_continuity.txt"
    "forwarding/subscription_restart.txt"
    "forwarding/websocket_host_fallback.txt"
    "forwarding/nextoncall_rules.txt"
    "forwarding/pac.txt"
    "forwarding/proxy_chain_entry_auth.txt"
    "forwarding/proxy_chain_upstream_host.txt"
    "forwarding/regex_exact_resource.txt"
    "hot_reload/status_201.txt"
    "hot_reload/status_202.txt"
    "http3/http3_e2e.txt"
    "references/at_rule_commented_shared.txt"
    "references/at_rule_group_shared.txt"
    "references/at_rule_merge.txt"
    "references/at_rule_shared.txt"
    "regression/line_block_filter_effect.txt"
    "regression/rule_filter_routing_diagnostics.txt"
    "regression/rule_semantics_split_parsing.txt"
    "replay/delete_header.txt"
    "replay/forward_localhost_api.txt"
    "replay/full_modify_matrix.txt"
    "replay/host_redirect.txt"
    "replay/method_post.txt"
    "replay/multiple_rules.txt"
    "replay/path_prefix_forward.txt"
    "replay/referer.txt"
    "replay/request_body_mutations.txt"
    "replay/req_body.txt"
    "replay/req_cookies.txt"
    "replay/req_headers.txt"
    "replay/response_modification.txt"
    "replay/sse_req_headers.txt"
    "replay/url_params.txt"
    "replay/user_agent.txt"
    "replay/websocket_req_headers.txt"
    "request_modify/req_res_script.txt"
    "runtime/client_process_transport_attribution.txt"
    "socks5_tls/compare_header_mode.txt"
    "socks5_tls/host_redirect.txt"
    "socks5_tls/mock_response.txt"
    "socks5_tls/res_header.txt"
    "socks5_tls/routing_exceptions.txt"
    "socks5_udp/dns_redirect_domain.txt"
    "socks5_udp/dns_redirect_ip.txt"
    "system_proxy/basic_forwarding.txt"
    "tls/intercept_header_injection.txt"
    "tls/passthrough_localhost.txt"
    # Used by tests/test_udp_tunnels.py with ephemeral TCP and UDP echo ports.
    "udp_tunnels/loopback.txt"
    # Each driver substitutes its loopback origin and starts real tunnel clients.
    "udp_tunnels/inspection.txt" # tests/test_vpn_inspection.py
    "udp_tunnels/benchmark.txt" # tests/benchmark_vpn_inspection.py
    "udp_tunnels/protocol_rules_parity.txt" # tests/test_protocol_rules_parity.py
    # The official Hysteria client needs private loopback endpoints and live ports.
    "udp_tunnels/hysteria_status.txt"
    # These drivers own the probe sockets, client processes and trap port.
    "udp_tunnels/quic_diagnostics_denied.txt" # tests/test_quic_web_health.py
    "udp_tunnels/quic_recovery.txt" # tests/test_quic_recovery.py
    "values/status_code_value.txt"
    "websocket/decode_utf8_searchable.txt"
    "websocket/header_rules.txt"
)

WINDOWS_SKIP_RULES=(
    "tls/sni_callback.txt"
    "tls/tls_options.txt"
    "tls/tls_intercept_rule.txt"
    "forwarding/tunnel.txt"
    "pattern/protocol_wildcard.txt"
    # Replay script/BPDecode fixtures are covered by Linux rules CI and
    # test_replay_rules.sh. Keep them out of Windows rules sharding so adding
    # syntax-only fixtures does not rebalance expensive Windows shards.
    "replay/bp_decode.txt"
    "replay/req_res_script.txt"
)

should_skip_on_windows() {
    local rel_path="$1"
    if ! is_windows; then
        return 1
    fi
    local fixture
    for fixture in "${WINDOWS_SKIP_RULES[@]}"; do
        if [[ "$rel_path" == "$fixture" ]]; then
            return 0
        fi
    done
    return 1
}

should_skip_rule_fixture() {
    local rel_path="$1"
    local fixture

    for fixture in "${FIXTURE_ONLY_RULES[@]}"; do
        if [[ "$rel_path" == "$fixture" ]]; then
            return 0
        fi
    done

    if should_skip_on_windows "$rel_path"; then
        return 0
    fi

    return 1
}

collect_test_files() {
    local category="$1"

    if [[ -n "$category" ]]; then
        if [[ -d "${RULES_DIR}/${category}" ]]; then
            find "${RULES_DIR}/${category}" -name "*.txt" -type f 2>/dev/null | sort | while read -r rule_file; do
                local rel_path="${rule_file#$RULES_DIR/}"
                if should_skip_rule_fixture "$rel_path"; then
                    continue
                fi
                echo "$rule_file"
            done
        else
            echo -e "${RED}✗${NC} 分类不存在: $category" >&2
            exit 1
        fi
    else
        find "$RULES_DIR" -name "*.txt" -type f 2>/dev/null | sort | while read -r rule_file; do
            local rel_path="${rule_file#$RULES_DIR/}"
            if should_skip_rule_fixture "$rel_path"; then
                continue
            fi
            echo "$rule_file"
        done
    fi
}

build_proxy_once() {
    if [[ "$SKIP_BUILD" == "true" ]]; then
        if ! resolve_bifrost_release_bin >/dev/null 2>&1; then
            echo -e "${RED}✗${NC} 跳过编译但二进制文件不存在，请先编译"
            exit 1
        fi
        echo -e "${GREEN}✓${NC} 跳过编译，使用现有二进制"
        return 0
    fi

    info "编译代理服务器 (cargo build --release)..."
    cd "$PROJECT_DIR"
    if ! cargo build --release --bin bifrost; then
        echo -e "${RED}✗${NC} 编译失败"
        exit 1
    fi
    echo -e "${GREEN}✓${NC} 编译完成"
}

run_single_test() {
    local rule_file="$1"
    local test_index="$2"
    local proxy_port=$((BASE_PORT + test_index))
    local rel_path="${rule_file#$RULES_DIR/}"
    local result_file="${RESULTS_DIR}/result_${test_index}.txt"
    local log_file="${RESULTS_DIR}/log_${test_index}.txt"
    local data_dir="${RESULTS_DIR}/data_${test_index}"

    local timeout="${TIMEOUT:-60}"
    local fixture_timeout="${BIFROST_E2E_FIXTURE_TIMEOUT:-120}"

    mkdir -p "$data_dir"

    if ! port_is_available "$proxy_port" 2>/dev/null; then
        kill_bifrost_on_port "$proxy_port"
        local wait_free=0
        while ! port_is_available "$proxy_port" 2>/dev/null && [[ $wait_free -lt 50 ]]; do
            sleep_seconds 0.1
            wait_free=$((wait_free + 1))
        done
    fi

    local http_retries="${BIFROST_E2E_HTTP_RETRIES:-2}"

    {
        echo "TEST_FILE=$rel_path"
        echo "PROXY_PORT=$proxy_port"

        local test_id="${rel_path}:${proxy_port}"
        local test_pid
        TIMEOUT="$timeout" \
        TEST_ID="$test_id" \
        BIFROST_E2E_HTTP_RETRIES="$http_retries" \
        ECHO_HTTP_PORT="$ECHO_HTTP_PORT" \
        ECHO_HTTPS_PORT="$ECHO_HTTPS_PORT" \
        ECHO_WS_PORT="$ECHO_WS_PORT" \
        ECHO_WSS_PORT="$ECHO_WSS_PORT" \
        ECHO_SSE_PORT="$ECHO_SSE_PORT" \
        ECHO_PROXY_PORT="$ECHO_PROXY_PORT" \
        "$SCRIPT_DIR/test_rules.sh" \
            --no-build \
            --use-binary \
            --skip-mock-servers \
            -p "$proxy_port" \
            -d "$data_dir" \
            "$rule_file" > "$log_file" 2>&1 &
        test_pid=$!

        local watchdog_pid=""
        (
            set +e
            local watchdog_start="$SECONDS"
            while kill -0 "$test_pid" 2>/dev/null; do
                if [[ $((SECONDS - watchdog_start)) -ge "$fixture_timeout" ]]; then
                    break
                fi
                sleep_seconds 1
            done
            if kill -0 "$test_pid" 2>/dev/null; then
                echo "[TIMEOUT] fixture ${rel_path} exceeded ${fixture_timeout}s on port ${proxy_port}" >> "$log_file"
                # The fixture script spawns background processes (notably `bifrost`).
                # Killing only the script PID can leak children and keep the port busy.
                kill_process_tree "$test_pid"
                sleep 3
                # Best-effort: force-kill the whole process group on Unix if it's still around.
                if ! is_windows; then
                    kill -9 -- "-${test_pid}" 2>/dev/null || true
                fi
                kill_pid_force "$test_pid"
                kill_bifrost_on_port "$proxy_port"
            fi
        ) &
        watchdog_pid=$!

        if wait "$test_pid" 2>/dev/null; then
            echo "STATUS=passed"
        else
            echo "STATUS=failed"
        fi

        kill "$watchdog_pid" 2>/dev/null || true
        if ! wait_for_pid_exit_bounded "$watchdog_pid" 3; then
            echo "[WARN] fixture watchdog cleanup exceeded 3s for ${rel_path}, killing watchdog pid ${watchdog_pid}" >> "$log_file"
            kill_process_tree "$watchdog_pid"
            kill_pid_force "$watchdog_pid"
        fi
        if ! is_windows; then
            wait "$watchdog_pid" 2>/dev/null || true
        fi

        local passed=$(grep "^Passed:" "$log_file" 2>/dev/null | tail -1 | perl -pe 's/\e\[[0-9;]*m//g' | sed 's/.*: *//' | tr -d '[:space:]' || echo "0")
        local failed=$(grep "^Failed:" "$log_file" 2>/dev/null | tail -1 | perl -pe 's/\e\[[0-9;]*m//g' | sed 's/.*: *//' | tr -d '[:space:]' || echo "0")
        echo "PASSED=${passed:-0}"
        echo "FAILED=${failed:-0}"

        # Best-effort cleanup: ensure the port is released for retries / next runs.
        kill_bifrost_on_port "$proxy_port"
        if is_windows; then
            win_wait_port_free "$proxy_port" 20
        fi
    } > "$result_file"
}

print_progress() {
    local completed="$1"
    local total="$2"
    local fixture_name="${3:-}"
    local width=50
    local percent=$((completed * 100 / total))
    local filled=$((completed * width / total))
    local empty=$((width - filled))

    if [[ -t 1 ]]; then
        printf "\r${CYAN}进度: [${NC}"
        printf "%${filled}s" | tr ' ' '█'
        printf "%${empty}s" | tr ' ' '░'
        printf "${CYAN}] %3d%% (%d/%d)${NC}" "$percent" "$completed" "$total"
    else
        local bar=""
        bar+=$(printf "%${filled}s" | tr ' ' '█')
        bar+=$(printf "%${empty}s" | tr ' ' '░')
        if [[ -n "$fixture_name" ]]; then
            printf "进度: [%s] %3d%% (%d/%d) %s\n" "$bar" "$percent" "$completed" "$total" "$fixture_name"
        else
            printf "进度: [%s] %3d%% (%d/%d)\n" "$bar" "$percent" "$completed" "$total"
        fi
    fi
}

print_failure_diagnostics() {
    local log_file="$1"
    [[ -f "$log_file" ]] || return 0

    local clean_log
    clean_log=$(mktemp)
    perl -pe 's/\e\[[0-9;]*m//g' "$log_file" > "$clean_log"

    local failure_excerpt
    failure_excerpt=$(awk '
        /│ 规则:/ { current_rule=$0; next }
        /【测试】/ { current_test=$0; next }
        /^✗ / {
            if (current_rule != "") print current_rule;
            if (current_test != "") print current_test;
            print $0;
            for (i = 0; i < 2; i++) {
                if (getline line) print line;
            }
            print "";
        }
    ' "$clean_log")

    if [[ -n "$failure_excerpt" ]]; then
        echo -e "    ${YELLOW}失败断言摘录:${NC}"
        printf '%s\n' "$failure_excerpt" | tail -60 | sed 's/^/      /'
    fi

    local warning_excerpt
    warning_excerpt=$(rg -n "请求速度测试第|响应速度测试第|超时: " "$clean_log" -S 2>/dev/null || true)
    if [[ -n "$warning_excerpt" ]]; then
        echo -e "    ${YELLOW}测速诊断摘录:${NC}"
        printf '%s\n' "$warning_excerpt" | tail -20 | sed 's/^/      /'
    fi

    rm -f "$clean_log"
}

aggregate_results() {
    local total_passed=0
    local total_failed=0
    local failed_suites=()
    local passed_suites=()

    for result_file in "${RESULTS_DIR}"/result_*.txt; do
        [[ -f "$result_file" ]] || continue

        local test_file=""
        local status=""
        local passed=0
        local failed=0

        while IFS='=' read -r key value; do
            value="${value%$'\r'}"
            case "$key" in
                TEST_FILE) test_file="$value" ;;
                STATUS) status="$value" ;;
                PASSED) passed="${value:-0}" ;;
                FAILED) failed="${value:-0}" ;;
            esac
        done < "$result_file"

        total_passed=$((total_passed + passed))
        total_failed=$((total_failed + failed))

        if [[ "$status" == "failed" ]]; then
            failed_suites+=("$test_file")
        else
            passed_suites+=("$test_file")
        fi
    done

    header "最终测试结果"

    echo -e "总断言数: $((total_passed + total_failed))"
    echo -e "通过: ${GREEN}${total_passed}${NC}"
    echo -e "失败: ${RED}${total_failed}${NC}"
    echo ""
    echo -e "测试套件: ${GREEN}${#passed_suites[@]} 通过${NC} / ${RED}${#failed_suites[@]} 失败${NC}"
    echo ""

    if [[ ${#failed_suites[@]} -gt 0 ]]; then
        echo -e "${RED}失败的测试套件:${NC}"
        for suite in "${failed_suites[@]}"; do
            echo "  - $suite"
            for f in "${RESULTS_DIR}"/result_*.txt; do
                if grep -q "TEST_FILE=$suite" "$f" 2>/dev/null; then
                    local idx="${f##*result_}"
                    idx="${idx%.txt}"
                    local log_file="${RESULTS_DIR}/log_${idx}.txt"
                    if [[ -f "$log_file" ]]; then
                        print_failure_diagnostics "$log_file"
                        echo -e "    ${YELLOW}最后 30 行日志:${NC}"
                        tail -30 "$log_file" | sed 's/^/      /'
                    fi
                    break
                fi
            done
        done
        echo ""
    fi

    if [[ ${#failed_suites[@]} -eq 0 ]]; then
        echo -e "${GREEN}═══════════════════════════════════════${NC}"
        echo -e "${GREEN}  ✓ 所有测试通过！${NC}"
        echo -e "${GREEN}═══════════════════════════════════════${NC}"
        return 0
    else
        echo -e "${RED}═══════════════════════════════════════${NC}"
        echo -e "${RED}  ✗ 有 ${#failed_suites[@]} 个测试套件失败${NC}"
        echo -e "${RED}═══════════════════════════════════════${NC}"
        return 1
    fi
}

cleanup() {
    set +e
    info "清理资源..."

    # 确保无论成功/失败/中断，都能回收后台任务，避免残留 bifrost/mock 进程占用端口。
    kill $(jobs -p) 2>/dev/null || true
    if is_windows; then
        kill_all_bifrost
    fi
    HTTP_PORT="${ECHO_HTTP_PORT:-${HTTP_PORT:-}}" \
    HTTPS_PORT="${ECHO_HTTPS_PORT:-${HTTPS_PORT:-}}" \
    WS_PORT="${ECHO_WS_PORT:-${WS_PORT:-}}" \
    WSS_PORT="${ECHO_WSS_PORT:-${WSS_PORT:-}}" \
    SSE_PORT="${ECHO_SSE_PORT:-${SSE_PORT:-}}" \
    MOCK_ECHO_PROXY_PORT="${ECHO_PROXY_PORT:-${MOCK_ECHO_PROXY_PORT:-}}" \
        "$SCRIPT_DIR/mock_servers/start_servers.sh" stop 2>/dev/null || true

    if [[ "$AUTO_RESULTS_DIR" == "true" ]] && [[ -n "$RESULTS_DIR" ]] && [[ -d "$RESULTS_DIR" ]]; then
        rm -rf "$RESULTS_DIR" 2>/dev/null || true
    fi
}

collect_failed_result_indices() {
    local result_file

    for result_file in "${RESULTS_DIR}"/result_*.txt; do
        [[ -f "$result_file" ]] || continue

        local status=""
        status=$(grep '^STATUS=' "$result_file" 2>/dev/null | tail -1 | cut -d'=' -f2-)
        if [[ "$status" != "failed" ]]; then
            continue
        fi

        local idx="${result_file##*result_}"
        idx="${idx%.txt}"
        printf '%s\n' "$idx"
    done
}

result_has_status() {
    local result_file="$1"
    [[ -f "$result_file" ]] || return 1

    local key value
    while IFS='=' read -r key value; do
        if [[ "$key" == "STATUS" && -n "${value%$'\r'}" ]]; then
            return 0
        fi
    done < "$result_file"

    return 1
}

result_failure_mentions_mock_outage() {
    local idx="$1"
    local log_file
    local log_files=(
        "${RESULTS_DIR}/log_${idx}.txt"
        "${RESULTS_DIR}/test_${idx}.log"
    )

    for log_file in "${log_files[@]}"; do
        [[ -f "$log_file" ]] || continue
        if grep -Eq \
            "Mock 服务器未运行|target machine actively refused|REQUEST_CONNECT_REFUSED|Connection refused|os error 10061" \
            "$log_file" 2>/dev/null; then
            return 0
        fi
    done

    return 1
}

count_mock_outage_failures() {
    local count=0
    local result_file idx status
    for result_file in "${RESULTS_DIR}"/result_*.txt; do
        [[ -f "$result_file" ]] || continue

        status=$(grep '^STATUS=' "$result_file" 2>/dev/null | tail -1 | cut -d'=' -f2-)
        [[ "$status" == "failed" ]] || continue

        idx="${result_file##*result_}"
        idx="${idx%.txt}"
        if result_failure_mentions_mock_outage "$idx"; then
            count=$((count + 1))
        fi
    done
    printf '%s\n' "$count"
}

ensure_mock_servers_alive() {
    local need_restart=false
    if ! is_http_echo_ready; then
        need_restart=true
    fi
    if ! is_https_echo_ready; then
        need_restart=true
    fi
    if ! is_ws_echo_ready; then
        need_restart=true
    fi
    if ! is_wss_echo_ready; then
        need_restart=true
    fi

    if [[ "$need_restart" == "false" ]]; then
        return 0
    fi

    warn "Mock 服务器不可用，尝试重启..."
    HTTP_PORT="$ECHO_HTTP_PORT" \
    HTTPS_PORT="$ECHO_HTTPS_PORT" \
    WS_PORT="$ECHO_WS_PORT" \
    WSS_PORT="$ECHO_WSS_PORT" \
    SSE_PORT="$ECHO_SSE_PORT" \
    MOCK_ECHO_PROXY_PORT="$ECHO_PROXY_PORT" \
        "$SCRIPT_DIR/mock_servers/start_servers.sh" stop 2>/dev/null || true
    HTTP_PORT="$ECHO_HTTP_PORT" \
    HTTPS_PORT="$ECHO_HTTPS_PORT" \
    WS_PORT="$ECHO_WS_PORT" \
    WSS_PORT="$ECHO_WSS_PORT" \
    SSE_PORT="$ECHO_SSE_PORT" \
    MOCK_ECHO_PROXY_PORT="$ECHO_PROXY_PORT" \
        "$SCRIPT_DIR/mock_servers/start_servers.sh" start-bg

    if wait_for_mock_servers_ready 60; then
        echo -e "${GREEN}✓${NC} Mock 服务器已重启"
        return 0
    fi

    echo -e "${RED}✗${NC} Mock 服务器重启失败"
    return 1
}

retry_failed_suites_once() {
    local failed_indices=()
    while IFS= read -r idx; do
        [[ -n "$idx" ]] && failed_indices+=("$idx")
    done < <(collect_failed_result_indices)

    if [[ ${#failed_indices[@]} -eq 0 ]]; then
        return 0
    fi

    local retry_budget="${BIFROST_E2E_RETRY_BUDGET_SECS:-300}"
    local retry_start=$SECONDS
    local retried=0
    local skipped=0

    local mock_outage_failures
    mock_outage_failures="$(count_mock_outage_failures)"
    local retry_all_mock_outage=false
    if [[ "$mock_outage_failures" -gt 0 && "$mock_outage_failures" -eq "${#failed_indices[@]}" ]]; then
        retry_all_mock_outage=true
        if [[ "$retry_budget" -lt 900 ]]; then
            retry_budget=900
        fi
        warn "失败套件均指向共享 Mock 服务器掉线，扩大串行重试范围并延长预算到 ${retry_budget}s"
    fi

    local max_retry_suites="${BIFROST_E2E_MAX_RETRY_SUITES:-10}"
    if [[ "$retry_all_mock_outage" != "true" && ${#failed_indices[@]} -gt $max_retry_suites ]]; then
        warn "失败套件过多 (${#failed_indices[@]} > ${max_retry_suites})，仅重试前 ${max_retry_suites} 个"
        failed_indices=("${failed_indices[@]:0:$max_retry_suites}")
    fi

    header "串行重试失败套件"
    info "首次运行失败 ${#failed_indices[@]} 个套件，按原端口逐个重试 (时间预算: ${retry_budget}s)"

    if is_windows; then
        info "Windows: 重试前清理残留 bifrost 进程..."
        kill_all_bifrost
        sleep 3
    fi

    if ! ensure_mock_servers_alive; then
        warn "Mock 服务器不可用，跳过全部重试"
        return 0
    fi

    local retry_fixture_timeout="${BIFROST_E2E_RETRY_FIXTURE_TIMEOUT:-${BIFROST_E2E_FIXTURE_TIMEOUT:-120}}"
    local saved_fixture_timeout="${BIFROST_E2E_FIXTURE_TIMEOUT:-}"
    export BIFROST_E2E_FIXTURE_TIMEOUT="$retry_fixture_timeout"

    local idx
    for idx in "${failed_indices[@]}"; do
        local elapsed=$(( SECONDS - retry_start ))
        if [[ $elapsed -ge $retry_budget ]]; then
            skipped=$(( ${#failed_indices[@]} - retried ))
            warn "重试时间预算已用尽 (${elapsed}s >= ${retry_budget}s)，跳过剩余 ${skipped} 个套件"
            break
        fi

        local remaining=$(( retry_budget - elapsed ))
        if [[ $remaining -lt 30 ]]; then
            skipped=$(( ${#failed_indices[@]} - retried ))
            warn "剩余时间不足 (${remaining}s < 30s)，跳过剩余 ${skipped} 个套件"
            break
        fi

        local result_file="${RESULTS_DIR}/result_${idx}.txt"
        local log_file="${RESULTS_DIR}/log_${idx}.txt"
        local data_dir="${RESULTS_DIR}/data_${idx}"
        local rule_rel=""
        local rule_file=""

        rule_rel=$(grep '^TEST_FILE=' "$result_file" 2>/dev/null | tail -1 | cut -d'=' -f2-)
        rule_file="${RULES_DIR}/${rule_rel}"

        if [[ -z "$rule_rel" || ! -f "$rule_file" ]]; then
            warn "无法定位失败套件 ${idx} 对应的规则文件，跳过重试"
            retried=$((retried + 1))
            continue
        fi

        info "重试 ${rule_rel} (proxy_port=$((BASE_PORT + idx))) [${elapsed}s/${retry_budget}s]"
        rm -rf "$data_dir" "$log_file" "$result_file"

        # Ensure the retry port is not held by a leaked proxy from the first run.
        # This matters on Unix too (not only Windows), otherwise retries can fail
        # with "Address already in use".
        local proxy_port="$((BASE_PORT + idx))"
        kill_bifrost_on_port "$proxy_port"
        local wait_free=0
        while ! port_is_available "$proxy_port" 2>/dev/null && [[ $wait_free -lt 100 ]]; do
            sleep_seconds 0.1
            wait_free=$((wait_free + 1))
        done

        if is_windows && ! ensure_mock_servers_alive; then
            warn "Mock 服务器不可用，无法重试 ${rule_rel}"
            {
                echo "TEST_FILE=$rule_rel"
                echo "PROXY_PORT=$proxy_port"
                echo "STATUS=failed"
                echo "PASSED=0"
                echo "FAILED=1"
            } > "$result_file"
            echo "Mock servers unavailable before Windows retry for ${rule_rel}" > "$log_file"
            retried=$((retried + 1))
            continue
        fi

        run_single_test "$rule_file" "$idx"
        retried=$((retried + 1))

        local status=""
        status=$(grep '^STATUS=' "$result_file" 2>/dev/null | tail -1 | cut -d'=' -f2-)
        if [[ "$status" != "passed" ]] && is_windows && result_failure_mentions_mock_outage "$idx"; then
            warn "重试命中 Mock 服务器掉线，重启 Mock 后补跑一次: ${rule_rel}"
            if ensure_mock_servers_alive; then
                rm -rf "$data_dir" "$log_file" "$result_file"
                kill_bifrost_on_port "$proxy_port"
                wait_free=0
                while ! port_is_available "$proxy_port" 2>/dev/null && [[ $wait_free -lt 100 ]]; do
                    sleep_seconds 0.1
                    wait_free=$((wait_free + 1))
                done
                run_single_test "$rule_file" "$idx"
                status=$(grep '^STATUS=' "$result_file" 2>/dev/null | tail -1 | cut -d'=' -f2-)
            fi
        fi
        if [[ "$status" == "passed" ]]; then
            echo -e "${GREEN}✓${NC} 重试通过: ${rule_rel}"
        else
            warn "重试仍失败: ${rule_rel}"
            if [[ -f "$log_file" ]]; then
                print_failure_diagnostics "$log_file"
                echo -e "    ${YELLOW}最后 20 行日志:${NC}"
                tail -20 "$log_file" | sed 's/^/      /'
            fi
        fi
    done

    if [[ -n "$saved_fixture_timeout" ]]; then
        export BIFROST_E2E_FIXTURE_TIMEOUT="$saved_fixture_timeout"
    else
        unset BIFROST_E2E_FIXTURE_TIMEOUT
    fi
}

is_http_echo_ready() {
    curl -sf --connect-timeout 2 --max-time 5 "http://127.0.0.1:${ECHO_HTTP_PORT:-3000}/health" >/dev/null 2>&1
}

is_https_echo_ready() {
    curl -skf --connect-timeout 2 --max-time 5 "https://127.0.0.1:${ECHO_HTTPS_PORT:-3443}/health" >/dev/null 2>&1
}

check_tcp_port_ready() {
    local host=$1
    local port=$2
    if command -v nc &>/dev/null; then
        nc -z "$host" "$port" >/dev/null 2>&1
    else
        # `/dev/tcp` is not supported by all bash builds on Windows.
        # Use Python (which is already a hard dependency of the E2E infra).
        local py
        py="$(python3_cmd 2>/dev/null || true)"
        if [[ -z "${py:-}" ]]; then
            return 1
        fi
        "$py" - "$host" "$port" <<'PY'
import socket
import sys

host = sys.argv[1]
port = int(sys.argv[2])
s = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
s.settimeout(1.0)
try:
    s.connect((host, port))
except Exception:
    sys.exit(1)
finally:
    try:
        s.close()
    except Exception:
        pass
sys.exit(0)
PY
    fi
}

is_ws_echo_ready() {
    check_tcp_port_ready 127.0.0.1 "${ECHO_WS_PORT:-3020}"
}

is_wss_echo_ready() {
    check_tcp_port_ready 127.0.0.1 "${ECHO_WSS_PORT:-3021}"
}

ensure_cargo_on_path

JOBS="${BIFROST_E2E_RULE_JOBS:-$(detect_cpu_count)}"
CATEGORY=""
SKIP_BUILD="false"
VERBOSE="false"
BASE_PORT=0
RETRY_FAILED_ONCE="false"
SHARD_INDEX="${BIFROST_E2E_RULE_SHARD_INDEX:-0}"
SHARD_TOTAL="${BIFROST_E2E_RULE_SHARD_TOTAL:-0}"

parse_args() {
    while [[ $# -gt 0 ]]; do
        case "$1" in
            -h|--help)
                usage
                ;;
            -j|--jobs)
                JOBS="$2"
                shift 2
                ;;
            -c|--category)
                CATEGORY="$2"
                shift 2
                ;;
            --no-build)
                SKIP_BUILD="true"
                shift
                ;;
            --base-port)
                BASE_PORT="$2"
                shift 2
                ;;
            --shard)
                if [[ -z "${2:-}" || ! "$2" =~ ^[0-9]+/[0-9]+$ ]]; then
                    echo -e "${RED}✗${NC} --shard 需要 N/M 格式，例如 1/4" >&2
                    exit 1
                fi
                SHARD_INDEX="${2%%/*}"
                SHARD_TOTAL="${2##*/}"
                shift 2
                ;;
            --retry-failed-once)
                RETRY_FAILED_ONCE="true"
                shift
                ;;
            -v|--verbose)
                VERBOSE="true"
                shift
                ;;
            *)
                warn "未知参数: $1"
                shift
                ;;
        esac
    done
}

main() {
    parse_args "$@"
    if truthy "${BIFROST_E2E_RETRY_FAILED_ONCE:-false}"; then
        RETRY_FAILED_ONCE="true"
    fi

    if [[ -z "${JOBS:-}" || "$JOBS" -lt 1 ]]; then
        JOBS=1
    fi
    if [[ "$SHARD_TOTAL" -lt 0 || "$SHARD_INDEX" -lt 0 || ( "$SHARD_TOTAL" -eq 0 && "$SHARD_INDEX" -ne 0 ) || ( "$SHARD_TOTAL" -gt 0 && ( "$SHARD_INDEX" -lt 1 || "$SHARD_INDEX" -gt "$SHARD_TOTAL" ) ) ]]; then
        echo -e "${RED}✗${NC} 分片参数无效: ${SHARD_INDEX}/${SHARD_TOTAL}" >&2
        exit 1
    fi
    local jobs_cap="${BIFROST_E2E_RULE_JOBS_CAP:-16}"
    if [[ -n "${jobs_cap:-}" && "$jobs_cap" -gt 0 && "$JOBS" -gt "$jobs_cap" ]]; then
        warn "并行度过高 (jobs=$JOBS)，为稳定性自动降级到 ${jobs_cap}。可通过 BIFROST_E2E_RULE_JOBS_CAP 或 --jobs 调整。"
        JOBS="$jobs_cap"
    fi
    if is_windows && [[ "$JOBS" -gt 1 ]]; then
        warn "Windows rules E2E 使用共享 mock servers，强制串行执行以避免并发夹具掉线"
        JOBS=1
    fi

    header "Bifrost 并行端到端测试运行器"
    echo "并行任务数: $JOBS"
    echo "起始端口(请求): ${BASE_PORT:-0}"
    if [[ -n "$CATEGORY" ]]; then
        echo "测试分类: $CATEGORY"
    fi
    if [[ "$RETRY_FAILED_ONCE" == "true" ]]; then
        echo "失败重试: 开启（串行重试一次）"
    fi
    if [[ "$SHARD_TOTAL" -gt 0 ]]; then
        echo "测试分片: ${SHARD_INDEX}/${SHARD_TOTAL}"
    fi
    echo ""

    if [[ -n "${BIFROST_E2E_RULE_RESULTS_DIR:-}" ]]; then
        RESULTS_DIR="$BIFROST_E2E_RULE_RESULTS_DIR"
        AUTO_RESULTS_DIR="false"
    else
        mkdir -p "$PROJECT_DIR/.bifrost-e2e-runs" 2>/dev/null || true
        RESULTS_DIR="$(mktemp -d "$PROJECT_DIR/.bifrost-e2e-runs/rules-XXXXXX")"
        AUTO_RESULTS_DIR="true"
    fi
    rm -rf "$RESULTS_DIR" 2>/dev/null || true
    mkdir -p "$RESULTS_DIR"
    mark_e2e_data_root "$RESULTS_DIR"
    export BIFROST_E2E_SANDBOX_DIR="$RESULTS_DIR"

    trap cleanup EXIT

    header "编译代理服务器"
    build_proxy_once

    header "启动共享 Mock 服务器"
    info "停止可能存在的旧 Mock 服务器..."
    "$SCRIPT_DIR/mock_servers/start_servers.sh" stop 2>/dev/null || true

    info "为共享 Mock 服务器分配动态端口..."
    local used_ports=""
    ECHO_HTTP_PORT="${ECHO_HTTP_PORT:-$(alloc_unique_port "$used_ports")}"; used_ports+="${used_ports:+,}${ECHO_HTTP_PORT}"
    ECHO_HTTPS_PORT="${ECHO_HTTPS_PORT:-$(alloc_unique_port "$used_ports")}"; used_ports+="${used_ports:+,}${ECHO_HTTPS_PORT}"
    ECHO_WS_PORT="${ECHO_WS_PORT:-$(alloc_unique_port "$used_ports")}"; used_ports+="${used_ports:+,}${ECHO_WS_PORT}"
    ECHO_WSS_PORT="${ECHO_WSS_PORT:-$(alloc_unique_port "$used_ports")}"; used_ports+="${used_ports:+,}${ECHO_WSS_PORT}"
    ECHO_SSE_PORT="${ECHO_SSE_PORT:-$(alloc_unique_port "$used_ports")}"; used_ports+="${used_ports:+,}${ECHO_SSE_PORT}"
    ECHO_PROXY_PORT="${ECHO_PROXY_PORT:-$(alloc_unique_port "$used_ports")}"; used_ports+="${used_ports:+,}${ECHO_PROXY_PORT}"
    export ECHO_HTTP_PORT ECHO_HTTPS_PORT ECHO_WS_PORT ECHO_WSS_PORT ECHO_SSE_PORT ECHO_PROXY_PORT

    export SERVER_LOG_DIR="$RESULTS_DIR/mock-logs"

    info "启动 Mock 服务器 (后台模式)..."
    HTTP_PORT="$ECHO_HTTP_PORT" \
    HTTPS_PORT="$ECHO_HTTPS_PORT" \
    WS_PORT="$ECHO_WS_PORT" \
    WSS_PORT="$ECHO_WSS_PORT" \
    SSE_PORT="$ECHO_SSE_PORT" \
    MOCK_ECHO_PROXY_PORT="$ECHO_PROXY_PORT" \
        "$SCRIPT_DIR/mock_servers/start_servers.sh" start-bg

    info "轮询等待 Mock 服务器就绪..."
    if wait_for_mock_servers_ready 60; then
        echo -e "${GREEN}✓${NC} Mock 服务器已就绪 (http=$ECHO_HTTP_PORT https=$ECHO_HTTPS_PORT ws=$ECHO_WS_PORT wss=$ECHO_WSS_PORT sse=$ECHO_SSE_PORT proxy=$ECHO_PROXY_PORT)"
    else
        echo -e "${RED}✗${NC} Mock 服务器就绪超时"
        "$SCRIPT_DIR/mock_servers/start_servers.sh" status 2>/dev/null || true
        exit 1
    fi

    header "收集测试文件"
    local test_files=()
    while IFS= read -r file; do
        [[ -n "$file" ]] && test_files+=("$file")
    done < <(collect_test_files "$CATEGORY")

    if [[ "$SHARD_TOTAL" -gt 0 ]]; then
        local sharded_test_files=()
        local shard_i=0
        for file in "${test_files[@]}"; do
            if [[ $(( (shard_i % SHARD_TOTAL) + 1 )) -eq "$SHARD_INDEX" ]]; then
                sharded_test_files+=("$file")
            fi
            shard_i=$((shard_i + 1))
        done
        test_files=("${sharded_test_files[@]}")
    fi

    local total_suites=${#test_files[@]}

    if [[ $total_suites -eq 0 ]]; then
        warn "没有找到测试文件"
        exit 0
    fi

    info "找到 $total_suites 个测试套件"

    info "选择可用端口段..."
    local selected_base_port
    if ! selected_base_port=$(pick_available_base_port "$BASE_PORT" "$total_suites"); then
        echo -e "${RED}✗${NC} 无法找到 $total_suites 个连续可用端口 (起始请求: $BASE_PORT)"
        exit 1
    fi
    BASE_PORT="$selected_base_port"
    info "已选择起始端口: $BASE_PORT"

    info "找到 $total_suites 个测试套件，使用 $JOBS 个并行任务"

    if is_windows; then
        info "Windows: 清理残留 bifrost 进程..."
        kill_all_bifrost
        sleep 2
    fi

    header "执行并行测试"

    local pids=()
    local completed=0
    local running=0
    local next_index=0
    local loop_sleep="0.1"
    local run_started_secs="$SECONDS"
    local runner_timeout="${BIFROST_E2E_RULE_RUNNER_TIMEOUT:-0}"

    if is_windows; then
        # MSYS bash is sensitive to frequent forks. Poll less aggressively on
        # Windows and rely on result files as the primary completion signal.
        loop_sleep="${BIFROST_E2E_WINDOWS_POLL_INTERVAL:-1}"
    fi

    while [[ $completed -lt $total_suites ]]; do
        if [[ "$runner_timeout" -gt 0 && $(( SECONDS - run_started_secs )) -ge "$runner_timeout" ]]; then
            warn "规则测试总时长超过 ${runner_timeout}s，主动终止未完成套件并输出诊断"
            for i in "${!pids[@]}"; do
                [[ -n "${pids[$i]:-}" ]] || continue
                local fixture_rel="${test_files[$i]#$RULES_DIR/}"
                local rf="${RESULTS_DIR}/result_${i}.txt"
                local lf="${RESULTS_DIR}/log_${i}.txt"
                if ! result_has_status "$rf"; then
                    {
                        echo "TEST_FILE=$fixture_rel"
                        echo "PROXY_PORT=$((BASE_PORT + i))"
                        echo "STATUS=failed"
                        echo "PASSED=0"
                        echo "FAILED=1"
                    } > "$rf"
                    echo "[TIMEOUT] rule runner exceeded ${runner_timeout}s while ${fixture_rel} was still running" >> "$lf"
                fi
                kill_process_tree "${pids[$i]}"
                kill_pid_force "${pids[$i]}"
                unset 'pids[i]'
            done
            echo ""
            aggregate_results || true
            return 1
        fi

        while [[ $running -lt $JOBS && $next_index -lt $total_suites ]]; do
            run_single_test "${test_files[$next_index]}" "$next_index" &
            pids[$next_index]=$!
            running=$((running + 1))
            next_index=$((next_index + 1))
            if is_windows; then
                sleep_seconds 0.5
            fi
        done

        for i in "${!pids[@]}"; do
            if [[ -z "${pids[$i]:-}" ]]; then
                continue
            fi

            local rf="${RESULTS_DIR}/result_${i}.txt"
            if result_has_status "$rf"; then
                if kill -0 "${pids[$i]}" 2>/dev/null && ! wait_for_pid_exit_bounded "${pids[$i]}" 5; then
                    local fixture_rel="${test_files[$i]#$RULES_DIR/}"
                    warn "测试套件已写入结果但清理超过 5s，强制回收: ${fixture_rel}"
                    kill_process_tree "${pids[$i]}"
                    kill_pid_force "${pids[$i]}"
                fi
                if ! is_windows; then
                    wait "${pids[$i]}" 2>/dev/null || true
                fi
                unset 'pids[i]'
                completed=$((completed + 1))
                running=$((running - 1))
                local fixture_rel="${test_files[$i]#$RULES_DIR/}"
                local result_status=""
                if [[ -f "$rf" ]]; then
                    while IFS='=' read -r key value; do
                        if [[ "$key" == "STATUS" ]]; then
                            result_status="${value%$'\r'}"
                            break
                        fi
                    done < "$rf"
                fi
                local label="${fixture_rel}"
                if [[ "$result_status" == "passed" ]]; then
                    label="✓ ${fixture_rel}"
                elif [[ "$result_status" == "failed" ]]; then
                    label="✗ ${fixture_rel}"
                fi
                print_progress "$completed" "$total_suites" "$label"
            elif ! kill -0 "${pids[$i]}" 2>/dev/null; then
                wait "${pids[$i]}" 2>/dev/null || true
                unset 'pids[i]'
                completed=$((completed + 1))
                running=$((running - 1))
                local fixture_rel="${test_files[$i]#$RULES_DIR/}"
                local result_status=""
                if [[ -f "$rf" ]]; then
                    while IFS='=' read -r key value; do
                        if [[ "$key" == "STATUS" ]]; then
                            result_status="${value%$'\r'}"
                            break
                        fi
                    done < "$rf"
                fi
                local label="${fixture_rel}"
                if [[ "$result_status" == "passed" ]]; then
                    label="✓ ${fixture_rel}"
                elif [[ "$result_status" == "failed" ]]; then
                    label="✗ ${fixture_rel}"
                fi
                print_progress "$completed" "$total_suites" "$label"
            fi
        done

        sleep "$loop_sleep"
    done

    echo ""
    echo ""

    if ! aggregate_results; then
        if [[ "$RETRY_FAILED_ONCE" == "true" ]]; then
            retry_failed_suites_once
            echo ""
            aggregate_results
        else
            return 1
        fi
    fi
}

main "$@"
