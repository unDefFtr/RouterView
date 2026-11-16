# Frontend JavaScript bundle

The production frontend is built by Vite into `frontend/dist`. This page
records the JavaScript chunk boundaries, why they are split that way, how the
bundle is measured, and the measured result of the RV-014R optimization.

## Chunk boundaries

There are 19 JavaScript chunks. Chunk file names carry a content hash, so use
`frontend/dist/.vite/manifest.json` or the build output rather than the names
below when comparing builds.

| Chunk | Contains | Raw | Gzip |
|---|---|---:|---:|
| `index-*.js` | application entry, router, API client, stores, shared components and Feather icons | 92.29 kB | 27.34 kB |
| `vue-*.js` | `vue`, `pinia`, `vue-router` (manual chunk) | 96.96 kB | 37.72 kB |
| `trafficScope-*.js` | ECharts core, line chart, grid, tooltip, canvas renderer | 466.67 kB | 156.55 kB |
| `TrafficView-*.js` | traffic history view and its history-only ECharts pieces (DataZoom) | 44.30 kB | 15.31 kB |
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

The chart runtime is already specialized. `frontend/src/composables/useECharts.ts`
registers `echarts/core` plus `LineChart`, `GridComponent`, `TooltipComponent`,
and `CanvasRenderer`, and `frontend/src/composables/useEChartsDataZoom.ts`
registers `DataZoomComponent` from the traffic history view only. Keep it that
way; do not import from the `echarts` root entry.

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

Build with a manifest and measure the emitted files:

```bash
pnpm --dir frontend build                      # typecheck, build, budget check
pnpm --dir frontend exec vite build --manifest # manifest for closure analysis
node frontend/scripts/check-bundle-budget.mjs  # aggregate raw and gzip totals
```

`frontend/scripts/check-bundle-budget.mjs` reports three different numbers,
and they are not interchangeable:

- aggregate emitted JavaScript: every `.js` file in `frontend/dist/assets`,
  including route chunks no single visitor downloads;
- cold entry JavaScript: the `index.html` import closure (entry plus `vue`);
- route-specific JavaScript: the import closure of one route component, and
  its cold total together with the entry closure.

Closure sizes come from `frontend/dist/.vite/manifest.json`; read each file
named by the closure and sum raw bytes and `gzipSync` bytes.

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
dependency. The measurement below is the production build after the canvas:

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
canvas, store and layout utilities. Aggregate JS headroom is now 967 B raw and
0 B gzip; further production additions require a new measurement and a
targeted reduction rather than a silent budget change.

The RV-022S interaction remediation added distinguishable link option names,
concentric loop geometry for coincident endpoints and a loading guard for user
viewport mutations without raising either budget. It also removed redundant
topology bookkeeping: the per-workspace epoch map was never needed after release
because the live record and its generation already fence stale responses, and
the queued-save set duplicated the post-save `localRevision` check. Two
consecutive production builds measured exactly 899,033 B / 310,000 B gzip JS, so
the gzip budget has no remaining headroom.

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

## Limit of this optimization

ECharts accounts for roughly half of the emitted JavaScript and is already the
minimal tree-shaken line/grid/tooltip/canvas build. The remaining candidate
cuts would change user-facing behavior: dropping `TooltipComponent` (about
24 kB raw), dropping `DataZoomComponent` (about 33 kB raw, and the traffic
history range control depends on it), or replacing ECharts with a hand-written
chart. The aggregate raw budget therefore cannot be reduced by a further 15%
without a behavior change; the reductions above are the safe end state.
