# SMA-848 closed-schema probes (2026-12-11 and 2026-12-12)

The probes test which JSON schemas the Anthropic structured-output API accepts. Model:
`claude-sonnet-5-5`. Two APIs ran the cases: the direct Anthropic API (Messages,
`output_config.format`, `json_schema`) and Bedrock (`Converse`, `outputConfig.textFormat`,
`global.anthropic.claude-sonnet-5-5`, `us-east-1`).

Result: for cases 01 to 14 and for cases 15 to 58, Bedrock gave the same accept or reject verdict
as the direct API. The error messages match. Bedrock returns a rejection as a `ValidationException`
that holds the same text. Bedrock ran cases 15 to 58 on 2026-12-12. The runners send
`max_tokens: 2000`. "Closed" means `additionalProperties: false`.

## Files

- `cases.jsonl`: cases 01 to 14. `cases2.jsonl`: cases 15 to 36. `cases3.jsonl`: cases 37 to 55.
  `cases4.jsonl`: cases 56 to 58.
- `probe.sh`: the direct-API runner. `probe-bedrock.sh`: the Bedrock runner.
- `out-anthropic/NNN.json`: the direct-API body of case `14 + NNN`, from `cases2.jsonl` then
  `cases3.jsonl` (001 is case 15, 041 is case 55).
- `out-anthropic-cases4/NNN.json`: the direct-API body of case `55 + NNN`.
- `out-bedrock/NNN.json` or `NNN.err`: the Bedrock result of case `14 + NNN` (001 is case 15, 044
  is case 58). A `.json` file is a success. A `.err` file is the error text.
- `run-anthropic-cases4.log` and `run-bedrock.log`: the printed lines of those two runs.
- Cases 01 to 14 have no recorded body.

`probe-bedrock.sh` uses `converse`, not `ConverseStream`. It records no request ID. The AWS CLI
shows the ID only with `--debug`, and `--debug` writes the session token.

The test `probe_values_match_s_and_s_prime` reads the bodies in `out-anthropic/`,
`out-anthropic-cases4/` and `out-bedrock/`.

## Rerun

The scripts have no default for `CASES` and `OUT`. Both variables must be set. A script refuses to
write into an `OUT` folder that exists and is not empty, unless `OVERWRITE=1` is set. The folders
`out-anthropic/`, `out-anthropic-cases4/` and `out-bedrock/` hold committed evidence. The test
reads them by case number. A rerun with the wrong `CASES` file puts the wrong case in a slot.

The scripts got these guards after the recorded runs. The request bodies did not change.
`probe-bedrock.sh` also deletes an old `NNN.json` or `NNN.err` before it writes a new result.

Run these commands from this folder. They regenerate the committed evidence exactly.

- `out-anthropic/` holds `cases2.jsonl` then `cases3.jsonl` in one numbering (001 is case 15, 041
  is case 55). Make the one input file first:
  `cat cases2.jsonl cases3.jsonl > cases23.jsonl; CASES=cases23.jsonl OUT=out-anthropic OVERWRITE=1 bash probe.sh`
- `out-anthropic-cases4/` holds `cases4.jsonl`:
  `CASES=cases4.jsonl OUT=out-anthropic-cases4 OVERWRITE=1 bash probe.sh`
- `out-bedrock/` holds `cases2.jsonl`, `cases3.jsonl` and `cases4.jsonl` in one numbering (001 is
  case 15, 044 is case 58):
  `cat cases2.jsonl cases3.jsonl cases4.jsonl > cases234.jsonl; CASES=cases234.jsonl OUT=out-bedrock OVERWRITE=1 bash probe-bedrock.sh`
- `cases.jsonl` (cases 01 to 14) has no recorded bodies. Use a new folder, for example
  `CASES=cases.jsonl OUT=out-cases01-14 bash probe.sh`.

Delete the temporary `cases23.jsonl` and `cases234.jsonl` files after the run.

## Cases 01 to 14

Both APIs gave identical results.

| Case | Schema shape | Result |
| --- | --- | --- |
| 01 | A property node with `properties` and `required`, no `type`, no `additionalProperties` | 400 `Invalid schema: Schema type is missing for schema: {...}` |
| 02 | Root `anyOf` with one typed object branch, no `additionalProperties` | 400 `For 'object' type, 'additionalProperties' must be explicitly set to false` |
| 03 | Root `anyOf` and root `$defs`; the branch has `$ref` beside closed `properties` | 400 `For 'anyOf', '$defs' is not supported` |
| 04 | The same as 03, but the branch is untyped and open | 400 `For 'anyOf', '$defs' is not supported` |
| 05 | Root `anyOf` of closed typed branches; the `$ref` target is inlined into each branch | **200** |
| 06 | `allOf` of two closed typed objects (`{a}` and `{b}`, each requires its property) | **200** |
| 07 | Typed closed parent with no `properties`, and `allOf` of two untyped open members `{a}` and `{b}` (no `$ref`) | **200** |
| 08 | Closed typed parent `{id}` beside `anyOf` of one closed branch `{x}` | 400 `For 'anyOf', 'additionalProperties, properties, required, type' is not supported` |
| 09 | `additionalProperties` is a schema (a map) | 400 `For 'object' type, 'additionalProperties: object' is not supported. Please set 'additionalProperties' to false` |
| 10 | `patternProperties` | 400 `For 'object' type, property 'patternProperties' is not supported` |
| 11 | Typed object with a `const` object value | 400 `Schema type 'const - complex' is not supported` |
| 12 | Typed object with `additionalProperties: true` | 400 `For 'object' type, 'additionalProperties: true' is not supported. Please set 'additionalProperties' to false` |
| 13 | A root `$defs` entry that is untyped and open, referenced by a property | 400 `Invalid schema: Schema type is missing for schema: {...}` |
| 14 | `allOf` of a `$ref` member and a closed member | 400 `Invalid schema: Cannot merge allOf schemas: schema 0 contains $ref. Consider resolving $ref before using allOf` |

## Cases 15 to 55

Direct API: `probe.sh` with cases 15 to 55. Each 200 has `stop_reason: end_turn`. Each error is
HTTP 400 `invalid_request_error`. A text that starts with `output_config.format.schema:` is
shortened to `schema:`. Bedrock gave the same verdict for every case.

| Case | Schema shape | Result |
| --- | --- | --- |
| 15 | Root `anyOf` with `$schema` and `title` | 200 |
| 16 | Root `anyOf` with `description` | 200 |
| 17 | Property `anyOf` with `description` and `default: null` | 200 (`{"o":null}`) |
| 18 | Case 08 after distribution: closed branches with the parent property `id` | 200 |
| 19 | Leaf `allOf` of `{string, pattern ^a}` and `{string, format date}` | 200, but the value `"3386-01-01"` breaks `pattern ^a` |
| 20 | Adjacently tagged: nested `anyOf` inside a branch property | 200 |
| 21 | Externally tagged: string `enum` branch and closed object branch | 200 |
| 22 | `minProperties` / `maxProperties` on a closed object | 400 `schema: For 'object' type, property 'minProperties' is not supported` |
| 23 | `dependentRequired` on a closed object | 400 `schema: For 'object' type, property 'dependentRequired' is not supported` |
| 24 | `type: ["object", "null"]` with closed `properties` | 200 |
| 25 | Root `anyOf` with 40 closed branches | 400 `The compiled grammar is too large, which would cause performance issues. Simplify your tool schemas or reduce the number of strict tools.` |
| 26 | One closed struct (with one `anyOf` `[string, null]` property) inlined at 30 properties | 400 `Schemas contains too many parameters with union types (30 parameters with type arrays or anyOf). This causes exponential compilation cost. Reduce the number of nullable or union-typed parameters (limit: 16 parameters with unions).` |
| 27 | `enum` with strings and `null`, no `type` | 200 |
| 28 | `const` string, no `type` | 200 |
| 29 | Closed object with `properties: {}` | 200 (`{}`) |
| 30 | Closed object with no `properties` key | 200 (`{}`) |
| 31 | Array of closed objects | 200 |
| 32 | Array of `anyOf` [closed object, `null`] | 200 |
| 33 | `anyOf` directly inside `anyOf` | 200 |
| 34 | Property `anyOf` with `title` | 200 |
| 35 | `unevaluatedProperties: false` on a closed object | 400 `schema: For 'object' type, property 'unevaluatedProperties' is not supported` |
| 36 | 12 levels of nested closed objects | 200 |
| 37, 38 | Root string `enum`; root `anyOf` of `const` strings | 200 (`"A"`) |
| 39 | Root array of closed objects | 200 |
| 40 | Root `{"type": "null"}` | 200 (`null`) |
| 41 | Root `type: ["string", "null"]` | 200 |
| 42 | Root `integer` | 200 |
| 43 | `type: ["string", "number"]` with `pattern` (the `Decimal` shape) | 200 (`"42.5"`) |
| 44 | `default` with an object value | 200 |
| 45 | `examples` with an object value | 200 |
| 46 | `default` with an array value | 200 |
| 47 | 40 optional properties | 400 `Schemas contains too many optional parameters (40), which would make grammar compilation inefficient. Reduce the number of optional parameters in your tool schemas (limit: 24).` |
| 48 | 30 required properties, each `anyOf` `[string, null]` | 400, the union text of case 26 (30 parameters, limit 16) |
| 49 | 30 required properties, each `type: [string, null]` | 400, the union text of case 26 (30 parameters, limit 16) |
| 50 | `anyOf` of `allOf`, open untyped members `{id}` and `{x}` | 200 (`{"id":"1","x":"a"}`) |
| 51 | `anyOf` of `allOf`, closed typed members `{id}` and `{x}` | 200 (`{"id":"a","x":"b"}`) |
| 52 | Leaf `allOf` (`pattern ^a`, `pattern b$`) beside `type: string` | 200 (`"ab"`) |
| 53 | About 2 011 schema nodes | 400, the grammar text of case 25 |
| 54 | About 5 011 schema nodes | 400, the grammar text of case 25 |
| 55 | About 10 011 schema nodes | 400 `schema: Invalid schema: Schema exceeds the maximum of 10000 subschemas.` |
| 56 | Distributed flattened parent: 3 closed branches, each with the same 10 optional properties (30 copies, 10 names) | 400 `Schemas contains too many optional parameters (30)` (limit 24). The API counts the copies. |
| 57 | Case 26 with a kept definition: one definition with one union property, referenced by 30 properties | 200. The API counts a kept definition one time. |
| 58 | One definition with one optional property, referenced by 30 properties | 200. The same count rule. |

## Limits

The API rejects these schemas. Bedrock rejects them in the same way, as a `ValidationException`.

- More than 16 union-typed properties (`anyOf` or a type array): cases 26, 48, 49.
- More than 24 optional properties: cases 47, 56.
- A grammar that is too large: cases 25, 53, 54.
- More than 10 000 subschemas: case 55.
