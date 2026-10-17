# RV-001 多设备架构与单设备假设盘点

当前是“一份全局配置 + 一个轮询器/Adapter + 一个实时仪表盘”，但流量历史已经具备 Router/接口归属。
以下约定是后续迁移目标，不是本次已经实现的能力；本次只交付静态源码盘点与目标契约，不实施代码迁移。

## 现状与迁移触点

盘点基线：`c6a5563`。表中路径相对仓库根目录，`::` 后为符号锚点；迁移目标均尚未实现。
`backend/src/router.rs::create_router` 的 `/api/config`、`/api/config/test-connection`、`/api/traffic`、
`/api/traffic/routers`、`/api/devices/{mac}`、`/api/probes`、`/ws`、`/api/ready` 是现有边界。
历史来源目录不是并行连接管理；`devices` 指终端 MAC 覆盖项，不是受监控路由器 CRUD。

| 源码锚点 | 隐式单设备假设 | 迁移目标 |
| --- | --- | --- |
| 启动与所有权：`backend/src/main.rs::main`；`backend/src/state.rs::AppState` | 创建一个 `PollEngine`；`config`、`last_snapshot`、`poller_control` 各一份。`AppState` 不直接持有 `RouterOsClient`。 | 按 Device ID 管理设备运行时，不复制整个 `AppState`；认证、DB、密钥与进程监督保留全局。 |
| Adapter 与轮询：`backend/src/poller/engine.rs::PollEngine/try_reconnect/switch_router_scope/fetch_and_transform/persist_exact_traffic`；`backend/src/backends/mod.rs::RouterBackend/RouterConnectionConfig`；`backend/src/backends/routeros/client.rs::RouterOsClient` | `client`、`last_conn_params`、`active_router_id`、`prev_counters`、`exact_counter_baselines`、`prev_snapshot`、`traffic_history`、`wan_traffic_history`、重连与 readiness 状态属于唯一活动 Router；`switch_router_scope` 是单 worker 切换身份并清缓存。 | 每设备独立 Adapter、基线、快照与退避；复用已显式接收 `router_id` 的 `persist_exact_traffic`。对象已由 Device ID 定位时，`fetch_all(&self)` 无需机械加设备参数。 |
| 配置与凭据：`backend/src/config_store.rs::MergedConfig/ConfigStore::load`；`backend/src/config.rs::Config`；`backend/src/api/system.rs::config_info/update_config/test_connection/readiness_check`；`backend/src/db/mod.rs::save_config_transaction` | 仅一组连接默认值；`config` 键、`config_revision` 与 `encrypted_secrets` 的 `router_password` 名称均全局唯一。空测试 body 使用默认连接，完整 draft 是独立一次性测试。 | 设备连接、poll interval、配置 revision 与凭据分域；部署与服务设置保留全局；draft 不从其他设备补字段。 |
| WS 初始与增量：`backend/src/ws/protocol.rs::ServerMessage/DashboardSnapshot`；`backend/src/ws/session.rs::run_session` | `snapshot/update/connection_status` 及快照无设备身份；初连和 lagged 恢复读同一快照，全体会话订阅同一广播。 | 消息显式 Device ID；每设备快照、diff 与恢复，广播设施及会话资源限制仍全局。 |
| 数据库与历史默认值：`backend/src/db/schema.rs::migrate_v1_core/migrate_v4_exact_traffic`；`backend/src/db/traffic_v4.rs::resolve_router/query_traffic_history_cancellable/current_router_for_target_on_connection`；`backend/src/api/traffic.rs::TrafficQueryParams/query_traffic/list_traffic_routers` | 精确流量已有 router/interface 归属；省略 `router_id` 回退配置 host，未匹配时还可取最近有历史的 Router。旧 `traffic_points/traffic_1m` 仅时间 + WAN 键；身份按硬件或地址解析，可能认领 legacy 历史。 | 复用精确历史域，设备调用不再隐式取“当前 Router”；旧版导出仅为兼容投影，不作多设备主数据；身份解析须识别软删除边界。 |
| 终端命名：`backend/src/api/devices.rs::list_overrides/update_override`；`backend/src/db/mod.rs::get_all_device_overrides/upsert_device_override/delete_device_override`；`backend/src/db/schema.rs::migrate_v1_core` | `device_overrides(mac PRIMARY KEY)` 无 Router 域；更新唯一缓存快照并广播。这些 “devices” 是终端 MAC。 | 覆盖项按 `(Device ID, normalized MAC)` 持久化、读写及广播，不影响其他设备上的同 MAC。 |
| 服务探测：`backend/src/api/probes.rs::list_probes/update_probes/reset_probes`；`backend/src/poller/engine.rs::run/start_probe_batch/probe_one` | `probe_targets`、结果及 stability 窗口与唯一 Dashboard 混放；`surge_ping` socket 位于 backend 主机，不经过 RouterOS Adapter。 | 目标、周期、阈值、结果及稳定性仍为服务级，与设备连接态解耦；加 Device ID 不等于实现各路由器出口探测。 |
| 前端实时域：`frontend/src/stores/dashboard.ts::useDashboardStore`；`frontend/src/stores/websocket.ts::handleMessage`；`frontend/src/App.vue::startApplication` | system/interfaces/wifi、`routerosConnected`、`lastPollTimestamp`、流量 buffer、`selectedWan` 与 WAN 名称键仅一份；消息总写同一 dashboard，登录后连接无设备选择的 `/ws` 并加载全局 overrides。 | 数据与设备状态按 Device ID 隔离，显式订阅；WS 传输连接状态独立，不代表路由器在线。 |
| 前端请求与并发：`frontend/src/api/index.ts::fetchFullConfig/updateConfig/testConnection/fetchDeviceOverrides/updateDeviceOverride` | 请求无设备参数；`latestConfigRevision/configMutationQueue/configMutationEpoch` 是模块 singleton。 | 设备请求显式 Device ID，设备 revision、队列、失效代次分别隔离；完整 draft 测试不混入其他设备连接字段；探测 API 继续全局。 |
| 页面上下文：`frontend/src/router/index.ts`；`frontend/src/views/SettingsView.vue/WizardView.vue/DashboardView.vue/DevicesView.vue`；`frontend/src/components/dashboard/*.vue`；`frontend/src/components/layout/TopNavbar.vue`；`frontend/src/components/devices/DeviceList.vue/DeviceDetail.vue` | 页面路由无设备上下文；设置和向导编辑唯一连接；展示读取默认数据，终端选择和编辑仅按 MAC。 | 明确选中 Device ID 并传入页面、数据读取与写操作，不能仅切换标题而仍使用全局数据。 |
| 前端缓存与复用点：`frontend/src/composables/useDeviceOverrides.ts::overrideMap/loaded/reconciliationVersion`；`frontend/src/views/TrafficView.vue::trafficSelector/loadRouterDirectory/cancelHistoryRequest`；`frontend/src/api/index.ts::fetchTrafficHistory` | MAC Map 只是写入确认桥，不是完整覆盖缓存。历史 API 支持可选 router selector；流量页已有 `selectedRouterId/selectedInterfaceId`、显式 selector、`AbortController/requestGeneration`，但初选取 `current_router_id`/首项且沿用全局 `selectedWan`。 | 复用取消与代次防迟到逻辑，接统一设备上下文，隔离 MAC、WAN 选择及待确认状态；历史来源选择不等于并行管理多台设备。 |
| 主看板历史回查：`frontend/src/components/dashboard/TrafficChart.vue::historySelector/loadHistory/mergedPoints` | selector 不传 `routerId`；`historyKey/loadedHistoryKey` 仅含时间范围与 `interfaceId/wanName`；API 与 WS 点按时间合并，无设备来源校验。与 `TrafficView` 显式传 ID 不同。 | 请求、历史失效键、来源校验均包含 Device ID；先确认同设备再合并，避免同名 WAN/相同接口标识复用上台设备历史。多 WAN 不等于多路由器。 |

搜索覆盖补充：后端 `RouterOsClient/RouterConnectionConfig` 命中归 Adapter 与连接测试，`AppState/last_snapshot`
归实时域，`router_password` 归配置凭据，`current_router_for_target_on_connection` 归历史默认值。
`db/maintenance.rs` 的明文密码检查属于全局备份安全；`key_cli.rs`、`db/key_management.rs`、`secrets.rs`
中的密码样例及 `router.rs`、`oidc_integration_tests.rs` 的状态构造属于测试，不是额外生产连接。
前端同类命中的 `*.test.ts` 是已有测试；展示组件消费相同 store，已按行为组归并。
`frontend/package.json` 与 `frontend/src` 搜索未发现 `useQuery/queryKey/useRouterStore`；当前使用 Pinia、REST selector
与组件历史键，不把示例查询库符号写成现有实现，也不为缓存键约定引入查询库。

## 目标契约

以下五项是后续多设备迁移必须满足的约定，不描述当前运行行为。

### Device ID

- Device 指受监控路由器，不是终端 MAC；规范逻辑名称为 `DeviceId`。
  公共值是不透明、稳定、不复用的字符串，复用 `routers.internal_uuid` 与历史 API 的 `router_id` 值。
  新注册设备由服务端生成 UUID v4；DB 整数 `routers.id` 仅作内部关联。
- ID 在首连成功前即可存在；改名、换地址、改凭据、重启均不改变 ID。
  IP、hostname、硬件序列号及接口名不是公共主键；存量 legacy 特殊字符串 ID 有效，不强加 UUID 格式校验。
- 设备数据、配置请求与订阅必须显式指定 Device ID；前端选择只决定当前视图，不隐式决定后端连接。
  无选择时显示选择/空态；未知 ID 返回未找到，不回退第一台或最近一台。
  历史 `router_id` 沿用同一身份值，不另造 public ID；新 WS 设备消息以 `device_id` 字段标识该值。
- 首次迁移仅将原 singleton 连接绑定一次到既有匹配 Router ID；尚无已知身份时创建一个 ID。
  无法归属的 legacy 历史保留原身份，不把同一配置/凭据广播复制给所有历史 Router。
  原单设备导入保留 DB override → env fallback → built-in 优先级；新增设备不隐式继承 legacy 环境连接。

### 连接状态

- 按 Device ID 保存 `PollReadinessState` 的 `starting/ready/degraded/stopped` 状态，
  沿用现有语义与 `router_connected`、最近成功轮询时间、失败计数、脱敏错误。
  `ready` 必须有成功采集；失败或过期数据不得继续冒充实时。
- “已删除”是独立管理生命周期，不是连接失败；A 断线不改变 B 的状态。
  浏览器 WS 已连接不等于任一路由器在线，WS 传输状态与设备连接状态分别表达。
- `/api/health` 表示服务存活；当前 `/api/ready` 依赖唯一 poller，是待迁移触点。
  迁移后不得用单台设备的布尔状态代表所有设备健康；归档设备不进入健康集合。

### Adapter 生命周期

- 复用 `RouterBackend` 与 `RouterOsClient`，不新增第二套 Adapter trait。
  进程协调器按 Device ID 管理 worker；每个运行设备至多持有一个长期 Adapter。
  Adapter 的 URL、auth、HTTP client、硬件信息及计数缓存归该设备实例，不跨设备复用。
- 启动/注册后独立执行 connect → fetch/轮询 → 失败退避重连。
  连接配置变化仅取消并等待该设备旧任务，然后重建其 Adapter；只改轮询周期不重建连接。
  完整 draft test 是短生命周期测试，不替换运行 Adapter，不借用其他设备的连接字段。
- 配置替换、删除、进程关闭均取消并等待关联任务，使旧运行代次失效；
  迟到的 connect/fetch/写库/广播不得重新发布旧结果。
  每设备重连、速率基线、快照 diff 互不影响；A 改凭据或重连不停止 B。
- 服务级 ICMP 与全库 rollup/prune 保持单一服务职责，不随每台设备启动而复制。
  ICMP 的目标、周期、阈值、结果、稳定性均独立于设备连接状态，不冒充指定路由器的出口质量。

### 数据缓存键

下表是逻辑键，不要求引入查询库；`interface_key` 是设备内的规范接口标识，不是显示名称。

| 数据或控制域 | 逻辑键 |
| --- | --- |
| 实时快照、连接态 | `[device_id, resource]` |
| 接口、实时 WAN buffer | `[device_id, interface_key]` |
| 流量历史查询 | `[device_id, selector, start_ms, end_ms, max_points]` |
| 终端覆盖及待确认覆盖 | `[device_id, lowercase_mac]` |
| 设备配置 revision、写队列、失效代次 | `[device_id]` |

- 流量 `selector` 使用 `['interface', interface_key]` 或 `['aggregate']`；
  类型标签避免聚合标记与真实接口名碰撞，WAN 名称选择应先解析到所属设备的接口标识。
  `selectedWan`、终端选中 MAC、请求取消状态也必须绑定设备上下文。
- 持久化复用 router/interface 复合归属与索引，不能仅按接口名、MAC 或时间读取跨设备数据。
  A/B 即使都有 `ether1`、相同 `interface_key` 和同 MAC，其缓存键、历史键与覆盖身份仍不同。
- 切换设备取消前一视图请求；迟到 HTTP 回复及旧 WS 消息只能更新所属设备域，
  不能覆盖当前其他设备；恢复快照取订阅设备，API/WS 历史合并先核实设备来源一致。
  `TrafficChart` 的请求及 `loadedHistoryKey` 均须纳入 Device ID，而非仅增加页面标题。
- 下列保持全局：认证/会话/权限、主题与 `routerview-theme` localStorage、OUI 前缀缓存、
  服务 ICMP、DB 句柄/保留期/维护、主密钥/`instance_id`、WS 会话资源限额、
  公共 origin/代理信任、进程关闭。对应现有边界见 `backend/src/state.rs::AppState`、
  `docs/operations.md`、`frontend/src/stores/theme.ts`、`frontend/src/composables/useMacVendor.ts`。
- 设备密码记录与加密上下文必须包含设备归属；主密钥全局不意味着密码槽位全局，
  不能继续用唯一 `router_password` 覆盖其他设备凭据。

### 设备删除语义

- 采用软删除、保留历史；这是目标功能，当前没有受监控路由器删除 API。
  删除线性化点先将设备退出可采集/可修改集合并使旧运行代次失效，
  与写入提交形成明确先后关系：此前已持久化提交的采样可留存，此后禁止写入或自动重连。
- 停止并等待该设备 worker、connect/fetch/重连结束，清除其凭据、运行配置、
  实时缓存、待确认覆盖及订阅；迟到结果不得恢复这些状态，其他设备不受影响。
- 保留稳定 ID、展示历史所需的最小设备/接口元数据，以及历史样本/rollup/gap；
  只读查询继续显式按 ID 可达，沿用全局保留期自然过期，不因删除而物理级联清历史。
  当前 `routers` 外键有 `ON DELETE CASCADE`，不能直接删除该行实现此契约。
- MAC 自定义名/类型配置随设备清理；不删共享服务设置、认证、OUI 或其他设备数据。
  当前选中设备被删除时退出实时视图、清空选择，不静默选择另一台。
- 同一硬件后续明确重新添加产生新 ID；不自动复活墓碑，不认领旧历史，ID 永不复用。
  `resolve_router` 及硬件唯一约束必须在迁移时识别墓碑/活动设备边界，
  不能通过重新采样绕过删除；归档数据不进入实时订阅与健康集合。

## 迁移验收场景

以下是后续代码迁移的验收要求，不是本次已运行的测试；本次只检查文档契约是否明确。

1. A/B 同名 `ether1`、相同接口标识及同 MAC：实时、历史、终端自定义名称/类型互不串用。
2. A 断线、换地址或改凭据：A 的 Device ID 不变；B 的采集、连接状态和缓存不受影响。
3. A → B 切换后：A 的迟到 HTTP/WS 结果不能覆盖 B；请求取消、消息归属与恢复快照均按设备处理。
4. 删除 A 后：无该设备任务、凭据、运行配置与实时缓存，不再写入或重连，B 不受影响；
   A 历史仍可显式按 ID 只读查询至保留期到期；同硬件显式重新添加使用新 ID，不自动复活或认领旧历史。
