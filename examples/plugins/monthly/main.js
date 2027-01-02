({
  summary() {
    const opening = 68;
    const added = [18, 24, 30, 42, 14];
    const redeemed = 40;
    const earned = added.reduce((a, b) => a + b, 0);
    const labels = ["第 1 周", "第 2 周", "第 3 周", "第 4 周", "月末"];
    return {
      tree: {
        title: "五月积分月报 · 演示数据",
        children: [
          { type: "Text", style: "body", text: "上月结余 68 分。第 4 周新增 42 分，获得积分最多。" },
          { type: "Metrics", items: [
            { label: "本月获得", value: "+" + earned },
            { label: "已兑换", value: "−" + redeemed },
            { label: "期末余额", value: String(opening + earned - redeemed) }
          ] },
          { type: "Plot", title: "每周获得积分", kind: "bar", labels, series: [{ name: "分", values: added }] },
          { type: "Table", columns: ["时间", "新增积分"], rows: labels.map((label, i) => [label, "+" + added[i]]) }
        ]
      }
    };
  }
})
