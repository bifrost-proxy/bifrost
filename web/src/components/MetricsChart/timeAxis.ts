import type { MetricsSnapshot } from "../../types";

type Sample = Pick<MetricsSnapshot, "timestamp">;

export function createTimeAxis(
  format: (timestamp: number) => string = new Intl.DateTimeFormat(undefined, {
    hour: "numeric",
    minute: "numeric",
    second: "numeric",
  }).format,
) {
  // Rolling history keeps the same immutable snapshots. Weak keys let evicted
  // samples and their labels be collected without a second retention policy.
  const labels = new WeakMap<Sample, string>();
  return (history: readonly Sample[]) =>
    history.map((sample) => {
      let label = labels.get(sample);
      if (label === undefined) {
        label = format(sample.timestamp);
        labels.set(sample, label);
      }
      return label;
    });
}
