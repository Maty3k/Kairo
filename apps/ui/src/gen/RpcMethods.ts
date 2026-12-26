// SPDX-License-Identifier: GPL-3.0-or-later
// Made from crates/kairo-rpc; don't edit. Its README says how to change the contract.
import type { ClipSaveParams } from "./ClipSaveParams";
import type { Empty } from "./Empty";
import type { EngineStatus } from "./EngineStatus";
import type { HelloParams } from "./HelloParams";
import type { HelloResult } from "./HelloResult";
import type { JobRef } from "./JobRef";
import type { ShutdownParams } from "./ShutdownParams";
import type { StatusParams } from "./StatusParams";

/** What each method takes and answers. */
export interface RpcMethods {
  /**
   * Opens a connection: the client says which version it speaks, and learns who the engine is.
   * Every connection starts with it. Error -32002 if the two speak different major versions.
   * A client may call it again to ask for other topics.
   */
  "engine.hello": { params: HelloParams; result: HelloResult };
  /**
   * What the engine is doing right now.
   */
  "engine.status": { params: StatusParams; result: EngineStatus };
  /**
   * Stops the engine: it answers, finishes the saves in flight, and ends, which closes the
   * connections. It works before `engine.hello` too.
   */
  "engine.shutdown": { params: ShutdownParams; result: Empty };
  /**
   * Saves the last seconds as a clip. The answer comes at once, with the id of the job.
   * `clip.saved` or `clip.failed` follows it with the same id, whatever happens to the save.
   */
  "clip.save": { params: ClipSaveParams; result: JobRef };
}
