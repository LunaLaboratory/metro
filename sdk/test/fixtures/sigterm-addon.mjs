// Exercises the SDK's SIGTERM path without needing an OS-delivered signal.
// `process.emit("SIGTERM")` invokes the same listener that `serve` installs.
import { serve } from "../../dist/index.js";

setTimeout(() => {
  process.emit("SIGTERM");
}, 100);

await serve(() => {
  // No work: termination must leave stdout empty.
});
