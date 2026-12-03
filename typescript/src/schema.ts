/**
 * JSON Schema helpers for structured output: making a schema strict, and a
 * small validator for the subset structured outputs use.
 */

/** A JSON Schema, as a plain object. */
export type JsonSchema = Record<string, unknown>;

/** JSON Schema for structured outputs: objects allow no extra properties. */
export function strictSchema(schema: unknown): unknown {
  if (Array.isArray(schema)) return schema.map(strictSchema);
  if (schema !== null && typeof schema === "object") {
    const out: Record<string, unknown> = {};
    for (const [k, v] of Object.entries(schema)) out[k] = strictSchema(v);
    if (out.type === "object" && !("additionalProperties" in out)) out.additionalProperties = false;
    return out;
  }
  return schema;
}

/** The value doesn't match the schema. */
export class ValidationError extends Error {
  constructor(message: string) {
    super(message);
    this.name = "ValidationError";
  }
}

function typeOf(v: unknown): string {
  if (v === null) return "null";
  if (Array.isArray(v)) return "array";
  if (typeof v === "number") return Number.isInteger(v) ? "integer" : "number";
  return typeof v;
}

function matchesType(v: unknown, type: string): boolean {
  const t = typeOf(v);
  return t === type || (type === "number" && t === "integer");
}

/**
 * Check a value against a schema. Supports `type`, `enum`, `const`,
 * `properties`, `required`, `additionalProperties`, `items`, `anyOf`,
 * `oneOf` and local `$ref`s into `$defs`/`definitions`. Throws `ValidationError`.
 */
export function validate(value: unknown, schema: JsonSchema, root: JsonSchema = schema, path = "$"): void {
  if (typeof schema.$ref === "string") {
    const m = /^#\/(\$defs|definitions)\/(.+)$/.exec(schema.$ref);
    const target = m ? (root[m[1]!] as Record<string, JsonSchema> | undefined)?.[m[2]!] : undefined;
    if (!target) throw new ValidationError(`${path}: unsupported $ref ${schema.$ref}`);
    validate(value, target, root, path);
    return;
  }
  for (const key of ["anyOf", "oneOf"] as const) {
    const options = schema[key] as JsonSchema[] | undefined;
    if (Array.isArray(options)) {
      const ok = options.some((s) => {
        try {
          validate(value, s, root, path);
          return true;
        } catch {
          return false;
        }
      });
      if (!ok) throw new ValidationError(`${path}: doesn't match any allowed schema`);
    }
  }
  if (schema.type !== undefined) {
    const types = Array.isArray(schema.type) ? (schema.type as string[]) : [schema.type as string];
    if (!types.some((t) => matchesType(value, t))) {
      throw new ValidationError(`${path}: expected ${types.join(" or ")}, got ${typeOf(value)}`);
    }
  }
  if (Array.isArray(schema.enum) && !schema.enum.some((e) => JSON.stringify(e) === JSON.stringify(value))) {
    throw new ValidationError(`${path}: must be one of ${JSON.stringify(schema.enum)}`);
  }
  if ("const" in schema && JSON.stringify(schema.const) !== JSON.stringify(value)) {
    throw new ValidationError(`${path}: must be ${JSON.stringify(schema.const)}`);
  }
  if (typeOf(value) === "object") {
    const obj = value as Record<string, unknown>;
    const props = (schema.properties as Record<string, JsonSchema> | undefined) ?? {};
    for (const req of (schema.required as string[] | undefined) ?? []) {
      if (!(req in obj)) throw new ValidationError(`${path}: missing required property \`${req}\``);
    }
    for (const [k, v] of Object.entries(obj)) {
      const sub = props[k];
      if (sub) validate(v, sub, root, `${path}.${k}`);
      else if (schema.additionalProperties === false) {
        throw new ValidationError(`${path}: unexpected property \`${k}\``);
      } else if (schema.additionalProperties && typeof schema.additionalProperties === "object") {
        validate(v, schema.additionalProperties as JsonSchema, root, `${path}.${k}`);
      }
    }
  }
  if (Array.isArray(value) && schema.items && typeof schema.items === "object") {
    value.forEach((v, i) => validate(v, schema.items as JsonSchema, root, `${path}[${i}]`));
  }
}
