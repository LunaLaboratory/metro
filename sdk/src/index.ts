export { defineAddon, serve } from "./serve.js";
export { RpcError } from "./errors.js";
export type { ErrorCode } from "./errors.js";
export {
  MAX_ID_BYTES,
  MAX_MESSAGE_BYTES,
  MAX_OUTSTANDING_REQUESTS,
  MAX_QUEUE_FRAMES,
  METRO_API_VERSION,
  METRO_API_VERSION_MAX,
  TIMETABLE_VERSION,
} from "./protocol.js";
export type { JsonObject, JsonValue } from "./json.js";
export type { Logger } from "./log.js";
export type {
  Capability,
  CommitEntry,
  LineEntry,
  Page,
  PageParams,
  RepoApi,
  RepoApplyChange,
  RepoApplyParams,
  RepoApplyResult,
  RepoDiffParams,
  RepoDiffResult,
  RepoDiffTarget,
  RepoHeadResult,
  RepoLinesResult,
  RepoLogParams,
  RepoLogResult,
  RepoShowParams,
  RepoShowResult,
  RepoStatusResult,
  RepoTagsResult,
  StatusEntry,
  StatusKind,
  TagEntry,
  WorktreeApi,
  WorktreeReadParams,
  WorktreeReadResult,
} from "./metro-api.js";
export type { AddonContext, AddonDefinition, AddonHandler } from "./types.js";
