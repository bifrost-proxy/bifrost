# 网络请求列表的列设置

## 功能范围

检查网络页普通请求列表的默认布局、显隐、拖动顺序、手动列宽、本地保存和恢复。使用独立 Chrome 配置和回环地址，不改变系统代理或设备证书。

## 前置条件

在仓库根目录安装前端依赖，确认 18786 至 18788 端口空闲。用 Bash 执行下列命令。若有手机证书询问，点击「暂不」。

```bash
export BIFROST_DISABLE_TRAY=1 BIFROST_SYNC_DISABLE_AUTO_LOGIN_PROMPT=1
export BIFROST_DATA_DIR="$(mktemp -d "$PWD/.bifrost-e2e-columns.XXXXXX")"
mkdir -p "$BIFROST_DATA_DIR/echo"
for i in {1..48}; do
  printf '{"column":%d}\n' "$i" > "$BIFROST_DATA_DIR/echo/columns-$i.json"
done
cargo build --release -p bifrost-cli
python3 -m http.server 18787 --bind 127.0.0.1 --directory "$BIFROST_DATA_DIR/echo" &
mock_pid=$!
./target/release/bifrost start --host 127.0.0.1 -p 18786 --unsafe-ssl --no-system-proxy --skip-cert-check --access-mode allow_all &
server_pid=$!
(cd web && BACKEND_PORT=18786 WEB_PORT=18788 exec node node_modules/vite/bin/vite.js --strictPort) &
web_pid=$!
trap 'kill "$server_pid" "$mock_pid" "$web_pid" 2>/dev/null || true' EXIT
```

等服务就绪后，在同一终端执行以下命令。

```bash
for i in {1..48}; do
  curl -fsS --noproxy "" --proxy http://127.0.0.1:18786 "http://127.0.0.1:18787/columns-$i.json" >/dev/null
done
```

## 测试用例

### TC-TCOL-01 默认布局与详情

1. 在新 Chrome 配置中打开 `http://127.0.0.1:18788/_bifrost/traffic`，使用亮色主题。
2. 点击一条 GET 请求，查看详情和表头。

预期有 48 条请求，默认依次显示序号、状态指示器、协议、方法、状态、客户端、账号、端口、规则、主机、路径、类型、大小、耗时、开始时间和结束时间。初始协议列宽 70 像素，详情中的路径与选中行一致。

### TC-TCOL-02 隐藏列、拖动排序和调宽

1. 点击工具栏「列设置」，取消勾选「账号」，用「主机」左侧手柄将其拖到「方法」前。点击列设置按钮收起面板。
2. 将「协议」表头的右边缘向右拖动，再水平和垂直滚动到列表中间。

预期表头和请求行同步隐藏账号，主机位于协议与方法之间。协议宽度增加，表头在滚动时停留在列表顶部并与各行对齐，详情仍显示原请求。

### TC-TCOL-03 刷新、暗色主题和重置

1. 刷新页面，检查账号是否隐藏、主机位置和协议宽度。切换为暗色主题，双击「协议」表头的右边缘。
2. 打开「列设置」重新勾选「账号」，点击「恢复默认」，再次刷新。

预期刷新后保留全部自定义项。暗色下表头和面板可读，双击仅恢复协议宽度至 70 像素。勾选后账号重新出现，恢复默认后重回 TC-TCOL-01 的列顺序和宽度，刷新不变。

### TC-TCOL-04 损坏的本地配置

1. 仅在独立测试页面的开发者工具中执行 `localStorage.setItem("bifrost-traffic-columns-v1", "{")`，刷新页面。
2. 打开「列设置」，点击「恢复默认」。

预期页面正常展示全部默认列，可正常打开面板，重置后 `localStorage.getItem("bifrost-traffic-columns-v1")` 返回 `null`。

## 清理

关闭独立测试浏览器，在启动服务的终端停止本次三个进程并清理临时目录。

```bash
kill "$server_pid" "$mock_pid" "$web_pid"
wait "$server_pid" "$mock_pid" "$web_pid" 2>/dev/null || true
trap - EXIT
case "$BIFROST_DATA_DIR" in "$PWD"/.bifrost-e2e-columns.??????) rm -rf -- "$BIFROST_DATA_DIR" ;; esac
```
