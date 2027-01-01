// Optional offline conversion. Only the official parser consumes Lang.
import { createLibrary, createParser } from "@openuidev/lang-core";
import { z } from "zod/v4";

const plain = (max) =>
  z
    .string()
    .min(1)
    .max(max)
    .refine(
      (s) =>
        s.trim() &&
        !/:\/\/|[<>\p{Cc}\u202a-\u202e\u2066-\u2069]|@Run|javascript:/iu.test(
          s,
        ),
    );

const definitions = {
  Report: z.strictObject({
    title: plain(40),
    body: plain(240),
    components: z.array(z.unknown()).max(3),
  }),
  Review: z.strictObject({ ref: z.literal("A12") }),
  Metrics: z.strictObject({
    items: z
      .array(z.array(plain(12)).length(2))
      .min(1)
      .max(3),
  }),
  Chart: z.strictObject({
    title: plain(24),
    labels: z.array(plain(32)),
    values: z.array(z.int().min(-999999).max(999999)).min(2).max(12),
  }),
  Table: z.strictObject({
    columns: z.array(plain(24)).min(1).max(6),
    rows: z.array(z.array(plain(256))).max(120),
  }),
};
const components = Object.entries(definitions).map(([name, props]) => ({
  name,
  description: name,
  props,
}));

function requireValid(ok) {
  if (!ok) throw Error("Expected a complete, literal Report or Review");
}

// Reject excessive nesting and nonliteral tokens before calling the parser.
// Round-trip the accepted tree because the streaming parser can repair input
// or drop trailing arguments, even when it returns a usable root.
function compact(source) {
  let depth = 0;
  const tokens =
    source.match(/"(?:[^"\\\r\n]|\\.)*"|[a-zA-Z]+|-?\d+|\S/gu) ?? [];
  for (const token of tokens) {
    if (token === "(" || token === "[") depth++;
    if (token === ")" || token === "]") depth--;
    requireValid(depth >= 0 && depth <= 6);
    requireValid(
      /^("|-?\d+$|[=[\](),]$)/u.test(token) ||
        token === "root" ||
        Object.hasOwn(definitions, token),
    );
  }
  requireValid(depth === 0);
  return tokens.join("");
}

function decode(node, root) {
  requireValid(
    node?.type === "element" && !node.partial && !node.hasDynamicProps,
  );
  const name = node.typeName;
  requireValid(
    (root ? ["Review", "Report"] : ["Metrics", "Chart", "Table"]).includes(
      name,
    ),
  );
  const props = definitions[name].parse(node.props);
  const parts =
    name === "Report" ? props.components.map((c) => decode(c, false)) : [];
  const args = Object.entries(props).map(([k, v]) =>
    k === "components"
      ? "[" + parts.map((p) => p.lang).join(",") + "]"
      : JSON.stringify(v),
  );
  const lang = name + "(" + args.join(",") + ")";
  let view = { type: name, ...props };
  if (name === "Report") {
    requireValid(new Set(parts.map((p) => p.view.type)).size === parts.length);
    view = {
      type: name,
      summary: { title: props.title, body: props.body },
      components: parts.map((p) => p.view),
    };
  }
  if (name === "Metrics")
    view.items = props.items.map(([label, value]) => ({ label, value }));
  if (name === "Chart")
    requireValid(props.labels.length === props.values.length);
  if (name === "Table")
    requireValid(
      props.rows.every((row) => row.length === props.columns.length),
    );
  return { lang, view };
}

export function convert(source) {
  requireValid(Buffer.byteLength(source) <= 16384);
  const literal = compact(source);
  const name = /^root\s*=\s*(Review|Report)\s*\(/u.exec(source.trim())?.[1];
  requireValid(name);
  const library = createLibrary({ root: name, components });
  const { root, meta } = createParser(library.toJSONSchema(), name).parse(
    source.trim(),
  );
  requireValid(
    !meta.incomplete &&
      !meta.errors.length &&
      !meta.unresolved.length &&
      !meta.orphaned.length &&
      meta.statementCount === 1,
  );
  const { lang, view } = decode(root, true);
  requireValid(literal === "root=" + lang);
  return { version: 1, view };
}
