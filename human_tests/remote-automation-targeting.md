# 浏览器定位与 macOS 局部截图回归

浏览器使用独立临时配置和回环页面。将 `BIFROST_TEST_CHROMIUM` 设为 Chromium 可执行文件的完整路径，确认文件可执行，再运行 `cargo test -p bifrost-automation --test browser_parity chromium_targeting_regressions`。未设置环境变量时用例会跳过，不能计为实测。

## TC-TARGET-01 封闭组件

在封闭根内嵌套开放根，用同层按钮完全遮住目标。普通点击应报 `ELEMENT_OCCLUDED`，两个按钮均未收到事件。移除遮挡后目标应收到点击。切换至其他标签后，在原标签悬停、拖拽，应由目标收到鼠标移动、另一按钮收到放下事件。延迟创建封闭组件和列表第 260 个组件均应能等待成功。

## TC-TARGET-02 键盘与弹窗

在文本框启用逐键输入，检查大写、标点、中文、Emoji 和 CRLF 的最终值，换行只出现一次。在首个按键按下时弹出对话框，检查返回 `partial`、弹窗信息和未完成的输入计数，再关闭弹窗。

## TC-TARGET-03 滚动后定位

在 DPR 1 和 2 的视口下向下滚动 400 CSS 像素，分别按视口、文档坐标截取同一按钮。检查图片实际宽度和坐标类型。用 ScreenshotFrame 将图片中心映射到视口坐标 (80, 100)，点击后按钮必须改变文字。

## TC-TARGET-04 原图裁剪

在已获录屏授权的 macOS 桌面运行 `BIFROST_TEST_SCREEN_CAPTURE=1 cargo test -p bifrost-automation --lib macos_live_region -- --nocapture`。对比限制为 320 像素的全屏预览和 60×40 逻辑点的局部截图。局部截图应保留更高采样率，视口逻辑宽度不变。再运行 `cargo test -p bifrost-automation --lib native_crop_before_scaling`，检查原生 CoreGraphics 编码尺寸和负原点坐标换算。
