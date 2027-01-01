({
  palette(_, host) {
    const { swatches } = host.get();
    const mix = new Map();
    for (const { color } of swatches) mix.set(color, (mix.get(color) || 0) + 1);
    return {
      total: swatches.length,
      swatches,
      names: swatches.map((s) => s.name),
      series: Array.from(mix, ([label, value]) => ({ label, value })),
    };
  },
  paint({ name, color }, host) {
    const { swatches } = host.get();
    if (!name.trim() || name.length > 40 || !/^#[0-9a-f]{6}$/i.test(color) || swatches.length >= 100)
      throw Error("Invalid swatch or palette full");
    swatches.push({ name: name.trim(), color: color.toUpperCase() });
    host.set({ swatches });
    return { total: swatches.length };
  },
})
