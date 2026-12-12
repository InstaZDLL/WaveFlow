// Asks the reference app's page a question and prints the answer.
//
//   bun scripts/native-reference/eval.ts --bin <path> --eval '<expression>'
//
// The expression may return a promise; it is awaited on the page. The
// helpers are installed first (`window.__wfb`, `window.__wfd`). The app is
// started if none answers on the port, and stopped afterwards.
import { equip, connect, launch, stop, arg } from "./launch";

process.on("exit", stop);
const expression = arg("eval", "");
if (!expression) throw new Error("--eval: an expression to run in the page");

launch();
const page = await connect();
await equip(page);
const value = await page.run(expression);
console.log(JSON.stringify(value, null, 2));
page.close();
