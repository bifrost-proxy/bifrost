const reasons = {
  plan_limit: [
    "内容过长，超过排版安全上限。",
    "Content exceeds the layout planning limit.",
  ],
  page_limit: [
    "超出本次页数上限，未输出部分图片。",
    "Page limit exceeded. No partial images were returned.",
  ],
  component_too_tall: [
    "单个组件无法放入一页。",
    "One component exceeds a full page.",
  ],
  table_limit: [
    "表格超出分页预算或包含无法绘制的字符。",
    "The table exceeds the layout budget or contains unsupported glyphs.",
  ],
  missing_glyph: [
    "本机字体无法绘制部分字符。",
    "Some characters are unavailable in local fonts.",
  ],
  busy: [
    "绘图任务已满，请稍后重试。",
    "Both render slots are busy. Try again later.",
  ],
  disabled: ["请求已关闭图片输出。", "Images were disabled in the request."],
  unsupported: [
    "当前通道不支持图片。",
    "This channel does not support images.",
  ],
  image_bytes: [
    "单张图片超过大小限制。",
    "An image exceeds the per-image byte limit.",
  ],
  total_bytes: [
    "图片总大小超过限制。",
    "Combined image size exceeds the byte limit.",
  ],
  encode_error: ["图片编码失败。", "Image encoding failed."],
} as const;

export function imageNotice(status: string | undefined, zh: boolean) {
  if (status && Object.hasOwn(reasons, status)) {
    return (
      reasons[status as keyof typeof reasons][zh ? 0 : 1] +
      (zh ? "以下显示完整文字。" : " Showing full text.")
    );
  }
  return zh
    ? "受通道、字体或资源限制，已降级为纯文字。"
    : "Channel, font or resource limit reached. Showing text.";
}
