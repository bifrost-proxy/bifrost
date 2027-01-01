import type en from "../en/toolbox";

const zhCN: Record<keyof typeof en, string> = {
  title: "工具箱",
  subtitle: "按场景聚合代理调试、路由编排与远程 AI 自动化工具。",
  backToToolbox: "工具箱",
  openToolAria: "打开 {title}",
  "group.proxyDebug.title": "代理与调试",
  "group.proxyDebug.subtitle": "变量、脚本、请求重放、页面调试与 VPN 路由策略。",
  "group.remoteAi.title": "远程与 AI 自动化",
  "group.remoteAi.subtitle": "跨设备调用、本机自动化、Agent 管家与 IM 通道。",
  "tool.values.title": "Values 变量",
  "tool.values.description": "管理规则引用的变量片段与复用响应模板。",
  "tool.scripts.title": "Scripts 脚本",
  "tool.scripts.description": "编写请求/响应改写与自定义协议解码脚本。",
  "tool.replay.title": "Replay 请求重放",
  "tool.replay.description": "构造、调试、保存并批量重放 HTTP/HTTPS 请求。",
  "tool.devtools.title": "DevTools 开发工具",
  "tool.devtools.description": "远程检查页面 DOM、控制台、存储与桥接网络请求。",
  "tool.vpnClient.title": "VPN 客户端",
  "tool.vpnClient.description": "导入本机配置，选择路由模式，连接或切换 VPN。",
  "tool.policy.title": "VPN 路由策略",
  "tool.policy.description": "可视化编排路由规则、共享方案、出口与设备账号。",
  "tool.remoteInvoke.title": "远程调用 Remote Invoke",
  "tool.remoteInvoke.description": "管理设备配对、远程 Shell 策略与文件访问授权。",
  "tool.automation.title": "桌面与浏览器自动化",
  "tool.automation.description": "配置 Computer Use 与 Browser Use 的权限、连接及安全策略。",
  "tool.viewPreview.title": "跨通道视图预览",
  "tool.viewPreview.description": "用同一份 JSON 预览网页、飞书卡片、微信图片和命令行文本。",
  "tool.ai.title": "Agent 管家 & IM",
  "tool.ai.description": "统一编排 Agent Manager、飞书/微信 IM 通道与外部 Runner。",
};

export default zhCN;
