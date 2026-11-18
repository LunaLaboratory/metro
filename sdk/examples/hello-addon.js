#!/usr/bin/env node
/**
 * Minimal Metro addon.
 *
 * stdout belongs to Timetable: never use console.log() here. Use ctx.log for
 * diagnostics (stderr).
 *
 * Run from a checkout after `npm run build`:
 *   node examples/hello-addon.js
 */
import { defineAddon, serve } from "../dist/index.js";

const addon = defineAddon({
  async handler(ctx) {
    ctx.log.info("hello-addon: args", JSON.stringify(ctx.args));

    ctx.progress(10);
    const head = await ctx.repo.head();
    ctx.log.info("repo.head", head.head === null ? "(unborn)" : head.head, `line=${head.line}`);

    ctx.progress(100);
  },
});

await serve(addon.handler);
