# kairo-rpc: the engine's contract

What a client can ask the engine, what the engine answers, what it tells its clients unasked, and
its errors. The engine, the mock engine, `kairo-cli`, the test harness and the interface are all
written against it. The version is in `PROTOCOL` (`src/types.rs`).

| Where | What |
|---|---|
| `src/registry.rs` | The one list of methods and notifications, at the end of the file |
| `src/types.rs`, `src/error.rs` | What they carry, and the errors |
| `fixtures/` | A message for each request, response, notification and error, and every enum value. They bind every implementation, in any language |
| `schema.json`, `apps/ui/src/gen/` | JSON Schema and TypeScript, made from the registry |

Messages are JSON-RPC 2.0, one object of at most 1 MiB behind a 4-byte big-endian length. The code
for that is in `kairo_core::rpc`.

## Rules

- Two programs can talk when their `major` is the same. Within one `major` the contract only
  grows: nothing is renamed, taken away or given another meaning.
- So every field added later is optional, and its comment says what it means when it is missing.
  Missing and null are the same.
- A reader passes over what it doesn't know: fields, enum values, notifications and kinds of
  error. Never use `deny_unknown_fields`, and give every enum an `Unknown`.
- Integers stay below 2^53. JavaScript's numbers aren't exact above that.
- No paths, window titles or typed keys. A clip goes by its id and its file's name.
- Some things stay the same in every `major`, so that an interface can always stop an engine of
  another one and start its own: the frames, `protocol.major` in `engine.hello`, error -32002
  with its `data`, and `engine.shutdown`.

## How to change it

1. Edit the types, and the registry for a new method or notification. The comments go into the
   TypeScript and the JSON Schema.
2. Raise `minor` in `PROTOCOL`.
3. Run `KAIRO_RPC_UPDATE=1 cargo test -p kairo-rpc`. It writes the TypeScript and the JSON Schema
   again; commit them.
4. Add the fixtures that the tests now ask for: `<name>.json`, or `<name>.<what differs>.json` for
   another case. New enum values go into `enums.json`. If a message that is already there has to
   change, the contract breaks: that takes a new `major`.
5. Teach the mock and the engine. Neither compiles until it answers a new method.
