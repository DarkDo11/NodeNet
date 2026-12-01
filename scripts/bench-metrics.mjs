// CPU-only synthetic metrics benchmark. Optional: pnpm bench:metrics --baseline=275bc0d
import fs from "node:fs";
import vm from "node:vm";
import { execFileSync } from "node:child_process";
import ts from "typescript";

const fixedNow = Date.now();
class BenchDate extends Date {
  constructor(...args) { super(...(args.length ? args : [fixedNow])); }
  static now() { return fixedNow; }
}
const day = 86_400_000;
const histories = Object.fromEntries(Array.from({ length: 17 }, (_, s) => [String(s),
  Array.from({ length: s === 16 ? 10592 : 10588 }, (_, i) => ({
    serverId: String(s), timestamp: fixedNow - (i < 3529 ? 8 * day + (3529 - i) * 60000 : (10588 - i) * 10000),
    cpuPercent: 20, ramPercent: 45, diskPercent: 30, ramUsedMb: 1024, ramTotalMb: 2048,
    diskUsed: "20G", diskTotal: "50G", loadAverage: [0.1, 0.2, 0.3], uptimeSec: 60000, uptime: "16h",
    totalRxBytes: i * 10000, totalTxBytes: i * 1000, rxBytes: i * 10000, txBytes: i * 1000,
    totalTrafficBytes: i * 11000, pingMs: 30, isOnline: true,
  })),
]));

function load(source, baseline = false) {
  const options = { target: ts.ScriptTarget.ES2020, module: ts.ModuleKind.CommonJS };
  const code = baseline
    ? source.slice(0, source.indexOf("export const useMetricsStore")).replace(/^import .*;\n/gm, "") + "\n;exports.normalizeHistory=normalizeHistory;exports.applyRetention=applyRetention;"
    : source;
  const context = { exports: {}, Date: BenchDate, Map, WeakMap, Set, Number, Math, Object, Array, window: { localStorage: { getItem: () => null } } };
  vm.runInNewContext(ts.transpileModule(code, { compilerOptions: options }).outputText, context);
  return context.exports;
}
function run(name, helper, baseline = false) {
  const times = [];
  let retained;
  for (let run = 0; run < 3; run++) {
    const start = performance.now();
    retained = Object.fromEntries(Object.entries(histories).map(([id, data]) => [id, helper.applyRetention(helper.normalizeHistory(id, data))]));
    times.push(performance.now() - start);
  }
  const liveStart = performance.now();
  let history = retained["0"];
  for (let i = 0; i < 10; i++) {
    const point = { ...history.at(-1), timestamp: fixedNow + i + 1 };
    history = baseline ? helper.applyRetention([...history, point]) : helper.appendHistoryPoint(history, [point]);
  }
  return { name, inputPoints: Object.values(histories).reduce((n, x) => n + x.length, 0), retainedPoints: Object.values(retained).reduce((n, x) => n + x.length, 0), preprocessingMs: times.map((x) => +x.toFixed(2)), medianMs: +times.sort((a, b) => a - b)[1].toFixed(2), tenAppendsMs: +(performance.now() - liveStart).toFixed(2) };
}
const baseline = process.argv.find((arg) => arg.startsWith("--baseline="))?.slice("--baseline=".length);
if (baseline) {
  const source = execFileSync("git", ["show", `${baseline}:src/stores/metricsStore.ts`], { encoding: "utf8" });
  console.log(JSON.stringify(run(`baseline ${baseline}`, load(source, true), true)));
}
console.log(JSON.stringify(run("current", load(fs.readFileSync("src/lib/metricsHistory.ts", "utf8")))));
