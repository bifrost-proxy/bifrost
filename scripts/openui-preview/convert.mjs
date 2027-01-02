import { convert } from "./adapter.mjs";
try {
  const chunks = [];
  let size = 0;
  for await (const chunk of process.stdin) {
    size += chunk.length;
    if (size > 16384) throw Error();
    chunks.push(chunk);
  }
  console.log(
    JSON.stringify(
      convert(
        new TextDecoder("utf-8", { fatal: true }).decode(Buffer.concat(chunks)),
      ),
      null,
      2,
    ),
  );
} catch {
  console.error("Invalid or unsupported OpenUI input (limit 16 KiB).");
  process.exitCode = 1;
}
