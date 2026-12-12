# Frontend JavaScript bundle

The production frontend is built by Vite into `frontend/dist`. This page
records the JavaScript chunk boundaries, why they are split that way, how the
bundle is measured, and the measured result of the RV-014R optimization.

## Chunk boundaries

The optimized build emits 25 JavaScript files. The table lists selected
chunks from earlier builds, including the chart split before the DataZoom
synchronization fix. Use the [budget baseline](#budget-baseline) for current
sizes and `frontend/dist/.vite/manifest.json` to resolve hashed names.

| Chunk | Contains | Raw | Gzip |
|---|---|---:|---:|
| `index-*.js` | application entry, router, API client, stores, shared components and Feather icons | 108.38 kB | 31.81 kB |
| `vue-*.js` | `vue`, `pinia`, `vue-router` (manual chunk) | 97.47 kB | 37.89 kB |
| `trafficScope-*.js` | ECharts core, line chart, grid, canvas renderer, chart tooltip overlay | 420.83 kB | 141.51 kB |
| `TrafficView-*.js` | traffic history view and its history-only ECharts pieces (DataZoom) | 44.30 kB | 15.29 kB |
| `SettingsView-*.js` | device settings view | 27.84 kB | 8.62 kB |
| `DashboardView-*.js` | device dashboard view | 22.94 kB | 7.86 kB |
| `WizardView-*.js` | onboarding wizard | 21.13 kB | 6.58 kB |
| `DevicesView-*.js` | terminal list view | 14.72 kB | 5.54 kB |
| `ManagedDeviceAddView-*.js` | add-managed-device view | 8.04 kB | 3.22 kB |
| `ManagedDevicesView-*.js` | managed device directory | 7.19 kB | 2.97 kB |
| `SetupRequiredView-*.js` | first-run setup view | 5.33 kB | 2.34 kB |
| `SessionsView-*.js` | sessions and pairing view | 5.16 kB | 2.30 kB |
| `LoginView-*.js` | login view | 3.97 kB | 1.97 kB |
| `DeviceRouteLayout-*.js` | per-device layout shell | 2.26 kB | 1.29 kB |
| `useDeviceHelpers-*.js` | shared device display helpers (dashboard, directory, detail) | 2.08 kB | 0.89 kB |
| `OidcCompleteView-*.js` | OIDC completion view | 2.02 kB | 1.19 kB |
| `PairView-*.js` | device pairing view | 1.64 kB | 1.11 kB |
| `AuthShell-*.js` | shared authentication shell | 0.92 kB | 0.55 kB |
| `internalRedirect-*.js` | safe internal redirect helper (login and OIDC completion) | 0.38 kB | 0.28 kB |

All route components are lazy (`component: () => import('@/views/...')` in
`frontend/src/router/index.ts`), so a cold route load is the entry closure plus
the route chunk.

## Why `vue` is a manual chunk and ECharts is not

`vue`, `pinia`, and `vue-router` are split through
`build.rollupOptions.output.manualChunks` in `frontend/vite.config.ts`. They
are needed by every route, and a manual chunk keeps them cacheable across
application deploys instead of re-hashing the large entry chunk on every
change.

ECharts is deliberately left to Rollup's implicit splitting. A manual
`echarts` chunk keyed on the `echarts/components` barrel would pull every
component re-exported from that barrel into one chunk, which would force the
history-only `DataZoomComponent` into the chunk the dashboard loads. The
current split keeps DataZoom in `TrafficView-*.js`, so the dashboard loads the
smaller `trafficScope-*.js` only.

The chart runtime is specialized. `frontend/src/composables/useECharts.ts`
registers `echarts/core` plus `LineChart`, `GridSimpleComponent`, and
`CanvasRenderer`, and `frontend/src/composables/useEChartsDataZoom.ts`
registers `DataZoomComponent` from the traffic history view only. The chart
does not register `TooltipComponent` or the axis-pointer stack; `useECharts.ts`
renders the axis tooltip, dashed pointer and timestamp label as a small DOM
overlay driven by `trafficTooltipContent` from the same option the canvas
renders. Keep the runtime split this way; do not import from the `echarts`
root entry.

## Feather icons

`frontend/src/components/shared/featherIcons.ts` imports the individual
`feather-icons/dist/icons/<name>.svg?raw` assets and exposes them as an
explicit map. The package's published entry is a webpack UMD bundle containing
all 287 icons, `classnames`, and `core-js`; a dynamic `feather.icons[name]`
lookup cannot be tree-shaken, so the whole bundle used to land in the entry
chunk.

`FeatherIcon.vue` looks the name up in that map, replaces the 24 px width and
height plus the `stroke-width` attributes in the raw SVG, and renders the
result. The DOM is unchanged: the SVG keeps its `feather feather-<name>`
classes, `viewBox`, `stroke="currentColor"`, and line-cap/line-join
attributes, and the wrapping span still fixes the inline size.

Rule: a new icon name requires an import and a map entry in
`featherIcons.ts`. Unknown names render nothing, and
`frontend/src/components/shared/FeatherIcon.test.ts` covers that contract. The
`feather-icons` package stays a dependency because the build reads its SVG
assets.

## Vue feature flags

`frontend/vite.config.ts` sets `__VUE_OPTIONS_API__: false`,
`__VUE_PROD_DEVTOOLS__: false`, and
`__VUE_PROD_HYDRATION_MISMATCH_DETAILS__: false`. Every component uses
`<script setup>` and every Pinia store is a setup store, so Vue's legacy
Options API path is dead production code. `vitest.config.ts` is untouched, so
tests keep Vue's default runtime flags.

## Measurement

Use Node.js 24.4.0 from `.nvmrc` and pnpm 10.24.0 from
`frontend/package.json`, matching `.github/workflows/ci.yml`. Run from the
repository root. The production build includes the authoritative budget check.
The last two commands are optional for route analysis.

```bash
pnpm --dir frontend install --frozen-lockfile
pnpm --dir frontend build                      # typecheck, build, budget check
pnpm --dir frontend exec vite build --manifest # manifest for closure analysis
node frontend/scripts/check-bundle-budget.mjs  # aggregate raw and gzip totals
```

`frontend/scripts/check-bundle-budget.mjs` checks individual files and
aggregate totals separately for JavaScript and CSS. It sums raw bytes and
per-file `gzipSync(contents, { level: 9 })` bytes. Compare exact bytes before
rounding to decimal kB. Route closures are separate measurements.

- aggregate emitted JavaScript: every `.js` file in `frontend/dist/assets`,
  including route chunks no single visitor downloads;
- cold entry JavaScript: the `index.html` import closure (entry plus `vue`);
- route-specific JavaScript: the import closure of one route component, and
  its cold total together with the entry closure.

For closure sizes, follow static imports in `frontend/dist/.vite/manifest.json`
and count each file once using the same compression settings.

## Budget baseline

The December 12 recovery measurements compare RV-022 (`6de7f2a`) with the
optimized build including the DataZoom fix. All figures are bytes. Use the
pinned Node.js 24.4.0 results for CI and future change budgets.

| Aggregate | RV-022 | Optimized | Limit | Remaining |
|---|---:|---:|---:|---:|
| JS raw (25 files) | 899,053 | 853,452 | 900,000 | 46,548 |
| JS gzip | 311,444 | 296,395 | 310,000 | 13,605 |
| CSS raw (20 files) | 357,803 | 357,803 | 375,000 | 17,197 |
| CSS gzip | 137,284 | 137,284 | 160,000 | 22,716 |

RV-022 exceeded the pinned JS gzip limit by 1,444 B. The optimization saves
15,049 B gzip. The largest optimized JS file, `trafficScope-*.js`, measures
421,237 B raw and 142,109 B gzip.

The same JS files compress differently across runtimes. Record
`process.versions.zlib` alongside `node --version` when comparing results.

| Runtime | zlib | RV-022 gzip | Optimized gzip | Remaining JS gzip |
|---|---|---:|---:|---:|
| Node.js 24.4.0 (CI) | `1.3.1-470d3a2` | 311,444 | 296,395 | 13,605 |
| Node.js 24.18.0 (historical Nix) | `1.3.2` | 309,984 | 294,988 | 15,012 |

Using the historical Nix headroom would overstate the CI allowance by 1,407 B.

## Measured result (RV-014R)

Baseline is commit `443b798`; final is the RV-014R branch. Figures below are
raw bytes / gzip bytes of the JavaScript closures.

| Measurement | Before | After | Change |
|---|---:|---:|---:|
| Aggregate JS (19 files) | 899.84 kB / 304.42 kB | 825.84 kB / 283.49 kB | -8.2% / -6.9% |
| Entry closure (2 files) | 263.25 kB / 86.21 kB | 189.25 kB / 65.06 kB | -28.1% / -24.5% |
| Login route-only (3 files) | 5.27 kB / 2.80 kB | 5.27 kB / 2.80 kB | unchanged |
| Login cold total | 268.52 kB / 89.01 kB | 194.52 kB / 67.85 kB | -27.6% / -23.8% |
| Device directory cold total | 270.43 kB / 89.18 kB | 196.44 kB / 68.02 kB | -27.4% / -23.7% |
| Device dashboard cold total | 754.94 kB / 251.79 kB | 680.94 kB / 230.62 kB | -9.8% / -8.4% |
| Traffic history cold total | 774.22 kB / 258.36 kB | 700.22 kB / 237.20 kB | -9.6% / -8.2% |
| Device settings cold total | 291.08 kB / 94.83 kB | 217.09 kB / 73.67 kB | -25.4% / -22.3% |

Per-chunk effect of the two changes:

- `index-*.js`: 161.53 kB -> 92.29 kB raw (-42.9%), from the Feather icon
  registry replacing the UMD bundle.
- `vue-*.js`: 101.72 kB -> 96.96 kB raw (-4.7%), from disabling the Vue
  Options API.
- The largest chunk is still `trafficScope-*.js` at 466.67 kB raw /
  156.55 kB gzip, unchanged.
- Login, device directory, and device settings closures do not contain
  `trafficScope-*.js`. Dashboard and traffic history closures do.
- The chunk count was unchanged at 19 JavaScript files at that baseline.

## Measured result (RV-022 topology canvas)

The RV-022 canvas is a lazy route chunk and adds no graph or canvas
dependency. The following historical RV-022S figures predate the final
`6de7f2a` measurement above.

| Measurement | Value | Budget |
|---|---:|---:|
| Aggregate JS (25 files) | 899,033 B / 310,000 B gzip | 900,000 B / 310,000 B |
| Aggregate CSS (20 files) | 357,803 B / 136,264 B gzip | 375,000 B / 160,000 B |
| Entry `index-*.js` | 108,544 B / 31,880 B gzip | - |
| Topology route `WorkspaceTopologyView-*.js` | 26,268 B / 9,453 B gzip | - |
| Topology route `WorkspaceTopologyView-*.css` | 5,386 B / 1,259 B gzip | - |

The entry grew by about 4.97 kB raw / 1.30 kB gzip because using the RV-021
snapshot, layout and save calls pulls their typed parsers out of the
tree-shaken client into the shared API chunk. The route chunk contains the
canvas, store and layout utilities. That build had 967 B raw and 0 B gzip
of aggregate JS headroom.

The RV-022S interaction remediation added distinguishable link option names,
concentric loop geometry for coincident endpoints and a loading guard for user
viewport mutations without raising either budget. It also removed redundant
topology bookkeeping: the per-workspace epoch map was never needed after release
because the live record and its generation already fence stale responses, and
the queued-save set duplicated the post-save `localRevision` check. Two
consecutive production builds measured exactly 899,033 B / 310,000 B gzip JS.

The RV-022R interaction remediation kept the route chunk smaller than the
original canvas by moving node-kind colors and link styling to CSS, replacing
the resize observer with a live rect read for zoom anchors, and using a
materialized position map instead of recomputing fallback placement. The
accessible link list is one native `<select>` rather than one tab stop per
link.

The CSS total fell from 374.48 kB / 148.78 kB gzip to 357.80 kB / 136.26 kB
gzip despite the new canvas styles. `frontend/src/assets/styles/fonts.css`
now imports the Latin-only `latin-400.css` and `latin-600.css` JetBrains Mono
subsets instead of the full per-script files. The MiSans CJK and Latin stacks
are unchanged. Non-Latin monospace text falls back through the existing
`--font-mono` stack. This was a targeted raw-CSS reduction required by the
canvas, not a general budget increase.

## Historical bundle headroom recovery (Nix Node.js 24.18.0)

The chart tooltip no longer uses `TooltipComponent` or the axis-pointer stack.
`useECharts.ts` switched to `GridSimpleComponent` and renders the same axis
tooltip, dashed pointer and timestamp label in a DOM overlay. The overlay keeps
the download/upload rows, missing-rate and gap states, theme colors, pointer
clamping and DataZoom coexistence, and it does not intercept pointer events.

| Measurement | Before | After | Change |
|---|---:|---:|---:|
| Aggregate JS (25 files) | 899.05 kB / 309.98 kB gzip | 853.45 kB / 294.99 kB gzip | -45.60 kB / -14.99 kB |
| `trafficScope-*.js` | 466.67 kB / 156.55 kB | 421.24 kB / 141.65 kB | -45.43 kB / -14.90 kB |
| `index-*.js` | 108.54 kB / 31.91 kB | 108.38 kB / 31.80 kB | -0.16 kB / -0.11 kB |

Dropping
`TooltipComponent` alone was measured at about 26 kB raw / 8.7 kB gzip;
dropping its axis-pointer dependency and using `GridSimpleComponent` accounts
for the rest. The DataZoom synchronization fix adds 412 B raw / 85 B gzip,
leaving 15,012 B of gzip headroom under Nix. Budgets, route splitting, DataZoom, graph
parsing, layout CAS and generation fencing are unchanged.

The overlay refresh is lifecycle-aware: the last in-plot pointer position is
retained, a `datazoom` or `finished` event schedules one animation-frame
recalculation against the rebuilt coordinate system, and pointer exit, resize,
option replacement, theme recreation and disposal cancel pending frames and
remove listeners. A stationary pointer therefore cannot keep tooltip values
from a pre-zoom transform, and a queued frame cannot resurrect a dismissed
overlay.

## Limit of this optimization

ECharts still accounts for roughly half of the emitted JavaScript. The
remaining candidate cuts would change user-facing behavior: dropping
`DataZoomComponent` (about 33 kB raw / 11 kB gzip, and the traffic history
range control depends on it) or replacing ECharts with a hand-written chart.
The aggregate budget should not be reduced by a further large step without a
behavior change; the reductions above are the safe end state.
