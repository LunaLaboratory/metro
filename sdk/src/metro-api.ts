import { RpcError } from "./errors.js";
import type { JsonObject, JsonValue } from "./json.js";

/** Transport used by the MetroAPI clients. `AddonSession` provides one. */
export interface RpcTransport {
  request(method: string, params: JsonObject): Promise<JsonObject>;
}

/** Common pagination parameters (`limit` 1..200, opaque `cursor`). */
export interface PageParams {
  readonly limit?: number;
  readonly cursor?: string | null;
}

/** Common pagination result. `next_cursor` is `null` at the end. */
export interface Page<T> {
  readonly items: T[];
  readonly next_cursor: string | null;
}

export type StatusKind = "added" | "modified" | "deleted" | "renamed";

export interface StatusEntry {
  readonly path: string;
  readonly staged: StatusKind | null;
  readonly unstaged: StatusKind | null;
  readonly untracked: boolean;
  readonly conflicted: boolean;
  readonly old_path: string | null;
}

export interface RepoHeadResult {
  readonly head: string | null;
  readonly line: string;
}

export interface CommitEntry {
  readonly id: string;
  readonly message: string;
  readonly author: string;
  readonly timestamp: number;
  readonly parents: string[];
  readonly line: string;
}

export interface RepoLogParams extends PageParams {
  readonly line?: string;
}

export type RepoLogResult = Page<CommitEntry>;

export interface RepoShowParams {
  /** Full commit id, `HEAD`, tag name, or line name. */
  readonly revision: string;
}

export interface RepoShowResult {
  readonly id: string;
  readonly message: string;
  readonly author: string;
  readonly timestamp: number;
  readonly parents: string[];
  readonly tree: string;
}

export interface RepoStatusResult extends Page<StatusEntry> {
  readonly line: string;
  readonly head: string | null;
  readonly clean: boolean;
}

export type RepoDiffTarget = "index" | "worktree" | "commit";

export interface RepoDiffParams {
  readonly base?: string;
  readonly target?: RepoDiffTarget;
  /** Required when `target` is "commit" (v2). */
  readonly to?: string;
  readonly path?: string;
  /** 0..20, default 3. */
  readonly context?: number;
}

export interface RepoDiffResult {
  readonly format: string;
  readonly diff: string;
}

export interface RepoDiffPageParams {
  readonly base?: string;
  readonly target?: RepoDiffTarget;
  /** Required when `target` is "commit" (v2). */
  readonly to?: string;
  readonly path?: string;
  /** 0..20, default 3. */
  readonly context?: number;
  /** 1..524288, default 65536. */
  readonly max_bytes?: number;
  readonly cursor?: string | null;
}

export interface RepoDiffPageResult {
  readonly format: string;
  readonly diff: string;
  readonly bytes: number;
  readonly truncated: boolean;
  readonly next_cursor: string | null;
}

export interface RepoBlobParams {
  readonly revision: string;
  readonly path: string;
  readonly offset?: number;
  /** 1..716800, default 65536. */
  readonly max_bytes?: number;
}

export interface RepoBlobResult {
  readonly revision: string;
  readonly path: string;
  readonly blob: string;
  readonly offset: number;
  readonly data: string;
  readonly bytes_read: number;
  readonly total_bytes: number;
  readonly truncated: boolean;
}

export interface TagEntry {
  readonly name: string;
  readonly target: string;
  readonly timestamp: number | null;
  readonly message: string | null;
}

export type RepoTagsResult = Page<TagEntry>;

export interface LineEntry {
  readonly name: string;
  readonly head: string | null;
  readonly current: boolean;
}

export type RepoLinesResult = Page<LineEntry>;

export interface WorktreeReadParams {
  readonly path: string;
  readonly offset?: number;
  /** 1..716800, default 65536. */
  readonly max_bytes?: number;
}

export interface WorktreeReadResult {
  readonly path: string;
  readonly offset: number;
  readonly data: string;
  readonly bytes_read: number;
  readonly total_bytes: number;
  readonly truncated: boolean;
}

export interface RepoApi {
  head(): Promise<RepoHeadResult>;
  log(params?: RepoLogParams): Promise<RepoLogResult>;
  show(params: RepoShowParams): Promise<RepoShowResult>;
  status(params?: PageParams): Promise<RepoStatusResult>;
  diff(params?: RepoDiffParams): Promise<RepoDiffResult>;
  /** MetroAPI v2 only. */
  diffPage(params?: RepoDiffPageParams): Promise<RepoDiffPageResult>;
  /** MetroAPI v2 only. Reads a path at a specific commit. */
  blob(params: RepoBlobParams): Promise<RepoBlobResult>;
  tags(params?: PageParams): Promise<RepoTagsResult>;
  lines(params?: PageParams): Promise<RepoLinesResult>;
  /** MetroAPI v2 only. Requires a granted write capability. */
  apply(params: RepoApplyParams): Promise<RepoApplyResult>;
}

/** Capability names accepted by `manifest = 2`. */
export type Capability =
  | "worktree.write"
  | "worktree.delete"
  | "repo.stage"
  | "repo.commit";

export type RepoApplyChange =
  | { readonly op: "put"; readonly path: string; readonly staging: string }
  | { readonly op: "delete"; readonly path: string }
  | { readonly op: "rename"; readonly from: string; readonly to: string };

export interface RepoApplyParams {
  readonly changes: readonly RepoApplyChange[];
  readonly stage?: boolean;
  readonly commit?: { readonly message: string };
}

export interface RepoApplyResult {
  readonly changed: string[];
  readonly staged: boolean;
  readonly commit: string | null;
  readonly line: string;
  readonly txid: string;
}

export interface WorktreeApi {
  read(params: WorktreeReadParams): Promise<WorktreeReadResult>;
}

function isRecord(value: unknown): value is JsonObject {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function malformed(method: string, detail: string): RpcError {
  return new RpcError("INTERNAL_ERROR", `Malformed MetroAPI result for ${method}: ${detail}`);
}

function requireString(object: JsonObject, field: string, method: string): void {
  if (typeof object[field] !== "string") throw malformed(method, `${field} must be a string`);
}

function requireNullableString(object: JsonObject, field: string, method: string): void {
  const value = object[field];
  if (value !== null && typeof value !== "string") {
    throw malformed(method, `${field} must be a string or null`);
  }
}

function requireBoolean(object: JsonObject, field: string, method: string): void {
  if (typeof object[field] !== "boolean") throw malformed(method, `${field} must be a boolean`);
}

function requireInteger(object: JsonObject, field: string, method: string): void {
  const value = object[field];
  if (typeof value !== "number" || !Number.isInteger(value)) {
    throw malformed(method, `${field} must be an integer`);
  }
}

function requireNullableInteger(object: JsonObject, field: string, method: string): void {
  const value = object[field];
  if (value !== null && (typeof value !== "number" || !Number.isInteger(value))) {
    throw malformed(method, `${field} must be an integer or null`);
  }
}

function requireStringArray(object: JsonObject, field: string, method: string): void {
  const value = object[field];
  if (!Array.isArray(value) || value.some((entry) => typeof entry !== "string")) {
    throw malformed(method, `${field} must be an array of strings`);
  }
}

function requirePage(
  object: JsonObject,
  method: string,
  checkItem: (item: JsonValue, method: string) => void,
): void {
  const items = object.items;
  if (!Array.isArray(items)) throw malformed(method, "items must be an array");
  for (const item of items) checkItem(item, method);
  requireNullableString(object, "next_cursor", method);
}

function checkCommitEntry(item: JsonValue, method: string): void {
  if (!isRecord(item)) throw malformed(method, "commit entry must be an object");
  requireString(item, "id", method);
  requireString(item, "message", method);
  requireString(item, "author", method);
  requireInteger(item, "timestamp", method);
  requireStringArray(item, "parents", method);
  requireString(item, "line", method);
}

function checkStatusEntry(item: JsonValue, method: string): void {
  if (!isRecord(item)) throw malformed(method, "status entry must be an object");
  requireString(item, "path", method);
  checkStatusKind(item, "staged", method);
  checkStatusKind(item, "unstaged", method);
  requireBoolean(item, "untracked", method);
  requireBoolean(item, "conflicted", method);
  requireNullableString(item, "old_path", method);
}

function checkStatusKind(object: JsonObject, field: string, method: string): void {
  const value = object[field];
  if (
    value !== null &&
    value !== "added" &&
    value !== "modified" &&
    value !== "deleted" &&
    value !== "renamed"
  ) {
    throw malformed(method, `${field} must be a status kind or null`);
  }
}

function checkTagEntry(item: JsonValue, method: string): void {
  if (!isRecord(item)) throw malformed(method, "tag entry must be an object");
  requireString(item, "name", method);
  requireString(item, "target", method);
  requireNullableInteger(item, "timestamp", method);
  requireNullableString(item, "message", method);
}

function checkLineEntry(item: JsonValue, method: string): void {
  if (!isRecord(item)) throw malformed(method, "line entry must be an object");
  requireString(item, "name", method);
  requireNullableString(item, "head", method);
  requireBoolean(item, "current", method);
}

function checkHead(result: JsonObject, method: string): void {
  requireNullableString(result, "head", method);
  requireString(result, "line", method);
}

function checkLog(result: JsonObject, method: string): void {
  requirePage(result, method, checkCommitEntry);
}

function checkShow(result: JsonObject, method: string): void {
  requireString(result, "id", method);
  requireString(result, "message", method);
  requireString(result, "author", method);
  requireInteger(result, "timestamp", method);
  requireStringArray(result, "parents", method);
  requireString(result, "tree", method);
}

function checkStatus(result: JsonObject, method: string): void {
  requireString(result, "line", method);
  requireNullableString(result, "head", method);
  requireBoolean(result, "clean", method);
  requirePage(result, method, checkStatusEntry);
}

function checkDiff(result: JsonObject, method: string): void {
  requireString(result, "format", method);
  requireString(result, "diff", method);
}

function checkDiffPage(result: JsonObject, method: string): void {
  requireString(result, "format", method);
  requireString(result, "diff", method);
  requireInteger(result, "bytes", method);
  requireBoolean(result, "truncated", method);
  requireNullableString(result, "next_cursor", method);
}

function checkBlob(result: JsonObject, method: string): void {
  requireString(result, "revision", method);
  requireString(result, "path", method);
  requireString(result, "blob", method);
  requireInteger(result, "offset", method);
  requireString(result, "data", method);
  requireInteger(result, "bytes_read", method);
  requireInteger(result, "total_bytes", method);
  requireBoolean(result, "truncated", method);
}

function checkTags(result: JsonObject, method: string): void {
  requirePage(result, method, checkTagEntry);
}

function checkLines(result: JsonObject, method: string): void {
  requirePage(result, method, checkLineEntry);
}

function checkApply(result: JsonObject, method: string): void {
  const changed = result["changed"];
  if (!Array.isArray(changed) || !changed.every((item) => typeof item === "string")) {
    throw malformed(method, "changed must be an array of strings");
  }
  requireBoolean(result, "staged", method);
  requireNullableString(result, "commit", method);
  requireString(result, "line", method);
  requireString(result, "txid", method);
}

function checkWorktreeRead(result: JsonObject, method: string): void {
  requireString(result, "path", method);
  requireInteger(result, "offset", method);
  requireString(result, "data", method);
  requireInteger(result, "bytes_read", method);
  requireInteger(result, "total_bytes", method);
  requireBoolean(result, "truncated", method);
}

function compactParams(values: Record<string, JsonValue | undefined>): JsonObject {
  const params: JsonObject = {};
  for (const [key, value] of Object.entries(values)) {
    if (value !== undefined) params[key] = value;
  }
  return params;
}

abstract class ClientBase {
  constructor(protected readonly transport: RpcTransport) {}

  protected async call<T>(
    method: string,
    params: JsonObject,
    check: (result: JsonObject, method: string) => void,
  ): Promise<T> {
    const result = await this.transport.request(method, params);
    if (!isRecord(result)) throw malformed(method, "result must be an object");
    check(result, method);
    // Unknown result fields are deliberately preserved and ignored by types.
    return result as unknown as T;
  }
}

export class RepoClient extends ClientBase implements RepoApi {
  head(): Promise<RepoHeadResult> {
    return this.call("repo.head", {}, checkHead);
  }

  log(params: RepoLogParams = {}): Promise<RepoLogResult> {
    return this.call(
      "repo.log",
      compactParams({ line: params.line, limit: params.limit, cursor: params.cursor }),
      checkLog,
    );
  }

  show(params: RepoShowParams): Promise<RepoShowResult> {
    if (typeof params?.revision !== "string") {
      throw new RpcError("INVALID_PARAMS", "repo.show requires revision");
    }
    return this.call("repo.show", { revision: params.revision }, checkShow);
  }

  status(params: PageParams = {}): Promise<RepoStatusResult> {
    return this.call("repo.status", compactParams({ limit: params.limit, cursor: params.cursor }), checkStatus);
  }

  diff(params: RepoDiffParams = {}): Promise<RepoDiffResult> {
    this.checkDiffParams(params);
    return this.call(
      "repo.diff",
      compactParams({
        base: params.base,
        target: params.target,
        to: params.to,
        path: params.path,
        context: params.context,
      }),
      checkDiff,
    );
  }

  diffPage(params: RepoDiffPageParams = {}): Promise<RepoDiffPageResult> {
    this.checkDiffParams(params);
    return this.call(
      "repo.diff_page",
      compactParams({
        base: params.base,
        target: params.target,
        to: params.to,
        path: params.path,
        context: params.context,
        max_bytes: params.max_bytes,
        cursor: params.cursor,
      }),
      checkDiffPage,
    );
  }

  blob(params: RepoBlobParams): Promise<RepoBlobResult> {
    if (typeof params?.revision !== "string" || typeof params?.path !== "string") {
      throw new RpcError("INVALID_PARAMS", "repo.blob requires revision and path");
    }
    return this.call(
      "repo.blob",
      compactParams({
        revision: params.revision,
        path: params.path,
        offset: params.offset,
        max_bytes: params.max_bytes,
      }),
      checkBlob,
    );
  }

  private checkDiffParams(params: RepoDiffParams | RepoDiffPageParams): void {
    if (params.target === "commit" && typeof params.to !== "string") {
      throw new RpcError("INVALID_PARAMS", 'repo.diff target "commit" requires to');
    }
    if (params.target !== "commit" && params.to !== undefined) {
      throw new RpcError("INVALID_PARAMS", 'repo.diff to is only valid with target "commit"');
    }
  }

  tags(params: PageParams = {}): Promise<RepoTagsResult> {
    return this.call("repo.tags", compactParams({ limit: params.limit, cursor: params.cursor }), checkTags);
  }

  lines(params: PageParams = {}): Promise<RepoLinesResult> {
    return this.call("repo.lines", compactParams({ limit: params.limit, cursor: params.cursor }), checkLines);
  }

  apply(params: RepoApplyParams): Promise<RepoApplyResult> {
    const body: JsonObject = {
      changes: params.changes as unknown as JsonValue,
    };
    if (params.stage !== undefined) body.stage = params.stage;
    if (params.commit !== undefined) body.commit = params.commit as unknown as JsonValue;
    return this.call("repo.apply", body, checkApply);
  }
}

export class WorktreeClient extends ClientBase implements WorktreeApi {
  read(params: WorktreeReadParams): Promise<WorktreeReadResult> {
    if (typeof params?.path !== "string") {
      throw new RpcError("INVALID_PARAMS", "worktree.read requires path");
    }
    return this.call(
      "worktree.read",
      compactParams({
        path: params.path,
        offset: params.offset,
        max_bytes: params.max_bytes,
      }),
      checkWorktreeRead,
    );
  }
}
