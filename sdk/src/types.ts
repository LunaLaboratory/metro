import type { Logger } from "./log.js";
import type { Capability, RepoApi, WorktreeApi } from "./metro-api.js";

/** Context given to an addon handler for one `addon.run`. */
export interface AddonContext {
  /** Arguments after `metro addon run <name> --`. */
  readonly args: readonly string[];
  readonly repo: RepoApi;
  readonly worktree: WorktreeApi;
  /** Diagnostics. Writes to stderr only. */
  readonly log: Logger;
  /** In-flight progress, 0..100. Sends `addon.progress` `phase:"running"`. */
  progress(value: number): void;
  /** Granted capabilities (`METRO_ADDON_CAPABILITIES`), api=2 only. */
  readonly capabilities: readonly Capability[];
  /** Private staging directory (`METRO_ADDON_STAGING`), or null. */
  readonly staging: string | null;
}

export type AddonHandler = (ctx: AddonContext) => Promise<void> | void;

/** Result of `defineAddon`. Addons pass `definition.handler` to `serve`. */
export interface AddonDefinition {
  readonly handler: AddonHandler;
}
