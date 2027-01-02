import {
  createContext,
  useCallback,
  useContext,
  useEffect,
  useMemo,
  useState,
  type ReactNode,
} from "react";
import type { EventCode, EventKind, LiveEvent } from "./events";

export type Locale = "zh-CN" | "en";

export type MessageParams = Record<string, string | number>;

const LOCALE_STORAGE_KEY = "fast-relay.console.locale.v1";

const en = {
  "common.sameOrigin": "same-origin",
  "common.close": "Close",
  "common.cancel": "CANCEL",
  "common.optional": "optional",
  "common.epochShort": "e{epoch}",
  "common.unknown": "UNKNOWN",
  "common.unrouted": "UNROUTED",
  "common.healthy": "HEALTHY",
  "common.draining": "DRAINING",
  "common.unhealthy": "UNHEALTHY",
  "common.active": "ACTIVE",
  "common.revoked": "REVOKED",
  "common.cell": "CELL",
  "common.endpoint": "ENDPOINT",
  "common.lease": "LEASE",
  "common.director": "DIRECTOR",
  "common.leaseLower": "lease {id}",
  "common.endpointLower": "endpoint {id}",

  "env.localCluster": "Local Cluster",
  "env.localDirectorSameOrigin": "Local Director (same-origin)",
  "env.errorProtocol": "Director Base URL must use http:// or https://",
  "env.errorInvalid": "Enter a valid Director Base URL",

  "language.label": "Interface language",
  "language.chinese": "中文",
  "language.english": "EN",
  "language.switchToChinese": "Switch interface to Chinese",
  "language.switchToEnglish": "Switch interface to English",

  "app.documentTitle": "Fast Relay · NOC Telemetry Control Room",

  "login.kicker": "FAST RELAY · DIRECTOR CONSOLE",
  "login.title": "NOC TELEMETRY CONTROL ROOM",
  "login.copy":
    "Connect this console to any fast-relay Director. Credentials stay in this session and are sent only to the selected Director admin API.",
  "login.baseUrlLabel": "DIRECTOR BASE URL",
  "login.baseUrlPlaceholder": "same-origin · or http://127.0.0.1:19480",
  "login.secretTab": "ADMIN SECRET",
  "login.jwtTab": "ADMIN JWT",
  "login.secretPlaceholder": "operator admin secret",
  "login.errorEmpty": "Enter an admin secret or admin JWT before authenticating.",
  "login.verifying": "VERIFYING CREDENTIALS…",
  "login.submit": "AUTHENTICATE",
  "login.footerCapability": "ES256 capability plane",
  "login.footerDesktop": "DESKTOP v{version} · {platform}",
  "login.footerOps": "DIRECTOR CONSOLE · OPS ROOM",
  "login.toastConnected": "Connected to {base}",

  "connection.title": "Director Connections",
  "connection.description":
    "Save multiple cluster endpoints for standalone web and Electron desktop sessions. Switching clusters re-authenticates against the selected Director.",
  "connection.currentLink": "Current link",
  "connection.savedEnvironments": "Saved environments",
  "connection.empty": "No saved environments yet. Add one below.",
  "connection.active": "active",
  "connection.connect": "Connect",
  "connection.deleteAria": "Delete {name}",
  "connection.addEnvironment": "Add environment",
  "connection.namePlaceholder": "staging-noc",
  "connection.nameAria": "Environment name",
  "connection.baseUrlAria": "Director base URL",
  "connection.save": "Save",

  "topbar.directorLink": "DIRECTOR LINK",
  "topbar.connectionAria": "Director connection environments",
  "topbar.connectionTooltip":
    "Switch clusters, save Director Base URLs, or connect to a remote control plane.",
  "topbar.commands": "COMMANDS",
  "topbar.openPaletteAria": "Open command palette",
  "topbar.pollingCadenceAria": "Polling cadence",
  "topbar.cadenceSeconds": "{seconds}S",
  "topbar.pause": "PAUSE",
  "topbar.refreshAria": "Refresh now",
  "topbar.refreshTooltip": "Invalidate cached queries and refetch all telemetry now",
  "topbar.adminSecret": "ADMIN SECRET",
  "topbar.adminJwt": "ADMIN JWT",
  "topbar.operator": "OPERATOR",
  "topbar.exit": "EXIT",
  "topbar.switchedTo": "Switched to {base} · authenticate to continue",
  "topbar.savedEnvironment": "Saved environment {name}",
  "topbar.pollingPaused": "Live polling paused",
  "topbar.pollingResumed": "Live polling resumed · 2s",
  "topbar.telemetryDegraded": "TELEMETRY DEGRADED",

  "error.http": "{message} (HTTP {status})",
  "error.clientNotConnected": "Director client is not connected",

  "kpi.aria": "Key metrics",
  "kpi.activeSplices": "ACTIVE SPLICES",
  "kpi.relayingCiphertext": "relaying ciphertext",
  "kpi.relayThroughput": "RELAY THROUGHPUT",
  "kpi.totalRelayed": "total {total} B relayed",
  "kpi.activeLeases": "ACTIVE LEASES",
  "kpi.shortTtlGrants": "short-TTL ES256 grants",
  "kpi.cellsOnline": "CELLS ONLINE",
  "kpi.capacitySplices": "capacity {capacity} splices",
  "kpi.routesControls": "ROUTES / CONTROLS",
  "kpi.hostControlLinks": "{controls} host control links",
  "kpi.revocations": "REVOCATIONS",
  "kpi.kickedSplices": "kicked {kicked} splices total",

  "topology.realTimeFabric": "REAL-TIME FABRIC",
  "topology.title": "LIVE TOPOLOGY MATRIX",
  "topology.statCells": "CELLS {healthy}/{total}",
  "topology.statRoutes": "ROUTES {count}",
  "topology.statSplices": "SPLICES {count}",
  "topology.statLeases": "LEASES {count}",
  "topology.streamPaused": "STREAM PAUSED",
  "topology.live": "LIVE {seconds}S",
  "topology.loading": "Loading director telemetry…",
  "topology.empty": "No Cells have registered with this Director yet.",
  "topology.svgAria": "Live relay topology",
  "topology.directorNodeAria": "Director control plane node",
  "topology.controlPlaneKicker": "CONTROL PLANE",
  "topology.controlPlaneTag": "DIRECTOR · ROUTING & AUTH ONLY",
  "topology.directorControlSub":
    "control plane · routing / ticket signing / heartbeat · carries no service traffic",
  "topology.dataPlaneTag": "DATA PLANE · END-TO-END ENCRYPTED",
  "topology.columnClients": "CLIENTS / ACTIVE LEASES",
  "topology.columnCells": "RELAY NODES · CELLS · BLIND CIPHERTEXT FORWARDING",
  "topology.columnEndpoints": "INTERNAL HOST ENDPOINTS",
  "topology.blindRelay": "BLIND RELAY",
  "topology.leaseAria": "Client lease {id} · {subject} → {endpoint}",
  "topology.leaseMeta": "lease {id} → {endpoint}",
  "topology.leaseTtl": "TTL {ttl}",
  "topology.moreLeases": "+{count} more leases",
  "topology.endpointStateActive": "ACTIVE",
  "topology.endpointStateIdle": "STANDBY",
  "topology.directorMeta": "v{version} · {routes} routes · {leases} leases",
  "topology.cellAria": "Cell {id}",
  "topology.cellSub": "{status} · epoch {epoch}",
  "topology.splices": "SPLICES {active}/{capacity}",
  "topology.endpointCount": "{count} EP",
  "topology.endpointAria": "Endpoint {id}",
  "topology.endpointSub": "route → {cell} · ep {epoch}",
  "topology.legendHealthy": "HEALTHY",
  "topology.legendDraining": "DRAINING",
  "topology.legendUnhealthy": "UNHEALTHY",
  "topology.legendActive": "ACTIVE FLOW",
  "topology.legendHint": "CLICK DIRECTOR / CELL / ENDPOINT / LEASE TO INSPECT",

  "detail.aria": "Dense resource tables",
  "detail.cells": "CELLS",
  "detail.routes": "ROUTES",
  "detail.activeLeases": "ACTIVE LEASES",
  "detail.filterCells": "filter cells",
  "detail.filterCellsAria": "Filter cells",
  "detail.filterRoutes": "filter routes",
  "detail.filterRoutesAria": "Filter routes",
  "detail.filterLeases": "filter leases",
  "detail.filterLeasesAria": "Filter leases",
  "detail.colCellState": "CELL / STATE",
  "detail.colLoad": "LOAD",
  "detail.colEp": "EP",
  "detail.colEndpoint": "ENDPOINT",
  "detail.colCell": "CELL",
  "detail.colEpoch": "EPOCH",
  "detail.colLeaseRoute": "LEASE / ROUTE",
  "detail.colSubjectExpiry": "SUBJECT / EXPIRY",
  "detail.emptyCells": "NO MATCHING CELLS",
  "detail.emptyRoutes": "NO MATCHING ROUTES",
  "detail.emptyLeases": "NO MATCHING LEASES",
  "detail.selectCellAria": "Select cell {id}",
  "detail.selectRouteAria": "Select route {id}",
  "detail.selectLeaseAria": "Select lease {id}",
  "detail.drainAria": "Drain {id}",
  "detail.draining": "DRAINING",
  "detail.drain": "DRAIN",
  "detail.revokeEndpointAria": "Revoke endpoint {id}",
  "detail.revokeLeaseAria": "Revoke lease {id}",
  "detail.revoke": "REVOKE",
  "detail.stickyRoute": "sticky route",
  "detail.expiry": "exp {clock} · ttl {ttl}",

  "inspector.nodeInspector": "Node inspector",
  "inspector.aria": "Node inspector",
  "inspector.header": "NODE INSPECTOR",
  "inspector.titleDirector": "DIRECTOR OVERVIEW",
  "inspector.titleCell": "CELL TELEMETRY",
  "inspector.titleEndpoint": "ENDPOINT ROUTE",
  "inspector.titleLease": "ACTIVE LEASE",
  "inspector.closeAria": "Close inspector",
  "inspector.directorOnline": "ONLINE",
  "inspector.directorOffline": "OFFLINE",
  "inspector.directorDetails": "CONTROL PLANE OVERVIEW",
  "inspector.directorCopy":
    "The Director only routes leases and relays heartbeats. Encrypted business traffic never traverses the control plane.",
  "inspector.directorHealthyCells": "HEALTHY CELLS",
  "inspector.directorRoutes": "ROUTES",
  "inspector.directorLeases": "ACTIVE LEASES",
  "inspector.directorVersion": "VERSION",
  "inspector.directorCellsList": "REGISTERED CELLS",
  "inspector.directorNoCells": "no cells registered",
  "inspector.identityDirectorSub": "control plane · {role} · v{version}",
  "inspector.identityCellSub": "{url} · epoch {epoch}",
  "inspector.identityEndpointSub": "route → {cell} · epoch {epoch}",
  "inspector.identityLeaseSub": "{endpoint} → {cell} · {subject}",
  "inspector.leaseMissingSub": "lease no longer present in active status snapshot",
  "inspector.cellDetails": "CELL DETAILS",
  "inspector.lastBeat": "last beat {age}",
  "inspector.activeSplices": "ACTIVE SPLICES",
  "inspector.capacity": "CAPACITY",
  "inspector.endpoints": "ENDPOINTS",
  "inspector.epoch": "EPOCH",
  "inspector.loadFactor": "LOAD FACTOR",
  "inspector.registeredEndpoints": "REGISTERED ENDPOINTS",
  "inspector.noEndpoints": "no endpoints registered",
  "inspector.drainCell": "DRAIN CELL",
  "inspector.drainCopy":
    "Route new resolves away from this Cell. Active splices are closed after the optional grace deadline.",
  "inspector.deadlineMs": "DEADLINE_MS",
  "inspector.working": "WORKING…",
  "inspector.drainCellButton": "DRAIN CELL",
  "inspector.secondConfirm": "SECOND CONFIRMATION REQUIRED",
  "inspector.drainConfirmBefore": "Mark ",
  "inspector.drainConfirmAfter": " draining",
  "inspector.drainConfirmGrace": " with {ms}ms grace?",
  "inspector.drainConfirmImmediate": " immediately?",
  "inspector.draining": "DRAINING…",
  "inspector.confirmDrain": "CONFIRM DRAIN",
  "inspector.routeState": "ROUTE STATE",
  "inspector.activeLeaseCount": "{count} active leases",
  "inspector.primaryCell": "PRIMARY CELL",
  "inspector.routingEpoch": "ROUTING EPOCH",
  "inspector.linkState": "LINK STATE",
  "inspector.leaseDetails": "LEASE DETAILS",
  "inspector.expiryMeta": "exp {clock} · ttl {ttl}",
  "inspector.subject": "SUBJECT",
  "inspector.cell": "CELL",
  "inspector.endpoint": "ENDPOINT",
  "inspector.epochLabel": "EPOCH",
  "inspector.issued": "ISSUED",
  "inspector.expires": "EXPIRES",
  "inspector.leaseGone":
    "This lease is not present in the current active snapshot. It was revoked or expired.",
  "inspector.activeLeasesOnCell": "ACTIVE LEASES ON CELL",
  "inspector.leaseCount": "{count} leases",
  "inspector.activeLeases": "ACTIVE LEASES",
  "inspector.revokeEndpoint": "REVOKE ENDPOINT",
  "inspector.revokeEndpointCopy":
    "Terminate every lease and in-flight splice bound to this endpoint across all Cells.",
  "inspector.reason": "REASON",
  "inspector.revokeEndpointButton": "REVOKE ENDPOINT",
  "inspector.revokeEndpointConfirmBefore": "Revoke ",
  "inspector.revokeEndpointConfirmAfter": " and kick all active splices on every Cell?",
  "inspector.revoking": "REVOKING…",
  "inspector.confirmRevoke": "CONFIRM REVOKE",
  "inspector.revokeLease": "REVOKE LEASE",
  "inspector.revokeLeaseCopy":
    "Revoke this exact short-TTL lease and kick its in-flight splice on the owning Cell.",
  "inspector.revokeLeaseButton": "REVOKE LEASE",
  "inspector.revokeLeaseConfirmBefore": "Revoke lease ",
  "inspector.revokeLeaseConfirmAfter": " and kick its active splice?",
  "inspector.feedbackFailed": "OPERATION FAILED",
  "inspector.feedbackDrainAck": "DRAIN ACKNOWLEDGED",
  "inspector.feedbackCell": "CELL",
  "inspector.feedbackDraining": "DRAINING",
  "inspector.feedbackNotifiedCell": "NOTIFIED_CELL",
  "inspector.feedbackRevokeTitle": "REVOKE COMPLETE · {target}",
  "inspector.feedbackRevoked": "REVOKED",
  "inspector.feedbackLeases": "LEASES",
  "inspector.feedbackNotifiedCells": "NOTIFIED_CELLS",
  "inspector.feedbackKickedSplices": "KICKED_SPLICES",
  "inspector.revokeTargetLease": "LEASE {id}",
  "inspector.revokeTargetEndpoint": "ENDPOINT {id}",
  "inspector.leaseRowsEmpty": "No active leases on this resource.",
  "inspector.leaseRowMeta": "{endpoint} · {subject} · exp {clock}",
  "inspector.revoke": "REVOKE",
  "inspector.deadlineError": "deadline_ms must be a non-negative integer",

  "workbench.tabEvents": "LIVE EVENT FEED",
  "workbench.tabMetrics": "PROMETHEUS TRENDS",
  "workbench.tabApi": "ADMIN API PLAYGROUND",
  "workbench.filterEvents": "filter events",
  "workbench.filterEventsAria": "Filter events",
  "workbench.clearFeed": "CLEAR FEED",
  "workbench.metricsViewAria": "Metrics view",
  "workbench.trends": "TRENDS",
  "workbench.parsedMetrics": "PARSED METRICS",
  "workbench.rawMetrics": "RAW /METRICS",
  "workbench.window": "WINDOW {count}",
  "workbench.paused": "PAUSED",
  "workbench.live": "LIVE {seconds}S",
  "workbench.sync": "SYNC {age}",
  "workbench.awaitingSample": "AWAITING SAMPLE",
  "workbench.recorded": "RECORDED {count}",
  "workbench.clearLog": "CLEAR LOG",
  "workbench.feedCleared": "FEED CLEARED — WAITING FOR CHANGES",
  "workbench.noEventsMatch": "NO EVENTS MATCH FILTER",
  "workbench.eventFeedAria": "Live event feed",
  "workbench.chartActiveSplices": "ACTIVE SPLICES",
  "workbench.chartGauge": "GAUGE",
  "workbench.chartThroughput": "FORWARD THROUGHPUT",
  "workbench.chartThroughputSub": "B/s · Δ COUNTER",
  "workbench.chartResolve": "RESOLVE REQUESTS",
  "workbench.chartCounter": "COUNTER",
  "workbench.chartRateLimit": "RATE-LIMIT BLOCKS",
  "workbench.chartDrains": "DRAIN OPERATIONS",
  "workbench.chartRevocations": "REVOCATIONS / KICKED",
  "workbench.chartKicked": "kicked {count}",
  "workbench.colMetric": "METRIC",
  "workbench.colLabels": "LABELS",
  "workbench.colValue": "VALUE",
  "workbench.colSource": "SOURCE",
  "workbench.metricsEmpty": "WAITING FOR /metrics AND CELL SCRAPES",
  "workbench.rawEmpty": "Awaiting /metrics scrape…",
  "workbench.noApiCalls": "NO API CALLS RECORDED",
  "workbench.copied": "COPIED",
  "workbench.copyJson": "COPY JSON",
  "workbench.requestBody": "REQUEST BODY",
  "workbench.responseLabel": "RESPONSE {kind}",
  "workbench.responseTextKind": "TEXT",
  "workbench.responseJsonKind": "JSON",
  "workbench.selectRequest": "SELECT A RECORDED REQUEST",

  "palette.title": "Command palette",
  "palette.aria": "Command palette",
  "palette.placeholder": "Search cells, endpoints, leases, drain / revoke / refresh…",
  "palette.empty": "NO COMMAND OR RESOURCE MATCHES",
  "palette.groupOperations": "Operations",
  "palette.groupCells": "Cells",
  "palette.groupEndpoints": "Endpoints",
  "palette.groupLeases": "Active Leases",
  "palette.kindAction": "OP",
  "palette.navigate": "navigate",
  "palette.run": "run",
  "palette.close": "close",
  "palette.engine": "cmdk · fuzzy command engine",
  "palette.refreshLabel": "refresh",
  "palette.refreshMeta":
    "Invalidate and refetch /v1/admin/status, /metrics, /healthz and Cell metrics",
  "palette.refreshKeywords": "reload snapshot telemetry",
  "palette.pauseLabel": "toggle pause",
  "palette.pauseResumeMeta": "Resume live polling (2s cadence)",
  "palette.pausePauseMeta": "Pause live polling (currently {seconds}s cadence)",
  "palette.pauseKeywords": "pause resume live stream polling cadence",
  "palette.environmentLabel": "switch director environment",
  "palette.environmentKeywords": "clusters connections saved environments director base url",
  "palette.languageLabel": "switch language",
  "palette.languageMetaEnglish": "Interface language: English → 中文",
  "palette.languageMetaChinese": "界面语言：中文 → English",
  "palette.languageKeywords": "language locale chinese english 中英文 切换语言",
  "palette.cellLabel": "cell {id}",
  "palette.cellMeta": "{status} · {splices}/{capacity} splices · epoch {epoch}",
  "palette.cellKeywords": "{id} {endpoints} inspect",
  "palette.drainLabel": "drain {id}",
  "palette.drainMeta": "POST /v1/admin/cells/{id}/drain · route new resolves away",
  "palette.drainKeywords": "drain {id} cell",
  "palette.endpointLabel": "endpoint {id}",
  "palette.endpointMeta": "route → {cell} · epoch {epoch}",
  "palette.endpointKeywords": "inspect {id} route",
  "palette.revokeEndpointLabel": "revoke {id}",
  "palette.revokeEndpointMeta": "POST /v1/admin/revoke · endpoint_id={id}",
  "palette.revokeEndpointKeywords": "revoke endpoint {id}",
  "palette.leaseLabel": "lease {id}",
  "palette.leaseMeta": "{endpoint} → {cell} · {subject}",
  "palette.leaseKeywords": "{id} {endpoint} {subject} inspect",
  "palette.revokeLeaseLabel": "revoke {id}",
  "palette.revokeLeaseMeta": "POST /v1/admin/revoke · lease_id={id}",
  "palette.revokeLeaseKeywords": "revoke lease {id} {endpoint}",

  "shortcut.palette": "palette",
  "shortcut.select": "select",
  "shortcut.drain": "drain",
  "shortcut.revoke": "revoke",
  "shortcut.filter": "filter",
  "shortcut.close": "close",
  "shortcut.counts": "{events} events · {apiCalls} API calls",

  "toast.drainSuccess": "Drain {cell} · notified={notified}",
  "toast.drainFailed": "Drain {cell} failed: {message}",
  "toast.revokeSuccess": "Revoke {target} · leases={leases} kicked={kicked}",
  "toast.revokeFailed": "Revoke failed: {message}",

  "event.kind.system": "system",
  "event.kind.cell": "cell",
  "event.kind.route": "route",
  "event.kind.lease": "lease",
  "event.kind.action": "action",
  "event.code.CELL_ONLINE": "CELL ONLINE",
  "event.code.CELL_DRAIN": "CELL DRAIN",
  "event.code.CELL_UNDRAIN": "CELL UNDRAIN",
  "event.code.CELL_HEALTHY": "CELL HEALTHY",
  "event.code.CELL_UNHEALTHY": "CELL UNHEALTHY",
  "event.code.CELL_EPOCH": "CELL EPOCH",
  "event.code.SPLICE_OPEN": "SPLICE OPEN",
  "event.code.SPLICE_CLOSE": "SPLICE CLOSE",
  "event.code.CONTROLS_SYNC": "CONTROLS SYNC",
  "event.code.HEARTBEAT": "HEARTBEAT",
  "event.code.CELL_OFFLINE": "CELL OFFLINE",
  "event.code.ROUTE_ADD": "ROUTE ADD",
  "event.code.ROUTE_MOVE": "ROUTE MOVE",
  "event.code.ROUTE_EPOCH": "ROUTE EPOCH",
  "event.code.ROUTE_REMOVE": "ROUTE REMOVE",
  "event.code.LEASE_ISSUED": "LEASE ISSUED",
  "event.code.LEASE_REVOKED": "LEASE REVOKED",
  "event.code.LEASE_EXPIRED": "LEASE EXPIRED",
  "event.code.REVOCATION": "REVOCATION",
  "event.code.SNAPSHOT": "SNAPSHOT",
  "event.code.TELEMETRY": "TELEMETRY",
  "event.code.API_DRAIN": "API DRAIN",
  "event.code.API_REVOKE": "API REVOKE",
  "event.code.API_ERROR": "API ERROR",
  "event.detail.cellOnline":
    "{url} · capacity {capacity} · epoch {epoch} · {controls} controls",
  "event.detail.cellDrain":
    "draining accepted · {activeSplices} active splices · capacity {capacity}",
  "event.detail.cellUndrain": "cell returned to active rotation",
  "event.detail.cellHealthy": "heartbeat window restored",
  "event.detail.cellUnhealthy": "heartbeat timeout exceeded",
  "event.detail.cellEpoch": "epoch {from} → {to}",
  "event.detail.spliceChanged":
    "active splices {from} → {to} · {endpoints} endpoints",
  "event.detail.controlsSync": "{count} controls registered{list}",
  "event.detail.heartbeat":
    "hb +{delta}ms · {active}/{capacity} splices · beat {clock}",
  "event.detail.cellOffline":
    "removed from Director routing · {controls} controls lost",
  "event.detail.routeAdd": "→ {cell} · epoch {epoch}",
  "event.detail.routeMove":
    "{fromCell} → {toCell} · epoch {fromEpoch} → {toEpoch}",
  "event.detail.routeEpoch": "epoch {from} → {to} · cell {cell}",
  "event.detail.routeRemove": "was routed to {cell} · epoch {epoch}",
  "event.detail.leaseIssued":
    "{endpoint} → {cell} · {subject} · ttl {ttl}",
  "event.detail.leaseRevoked":
    "{endpoint} → {cell} · {subject} · kicked · revocations {from} → {to}",
  "event.detail.leaseExpired":
    "{endpoint} → {cell} · {subject} · ttl elapsed",
  "event.detail.revocation": "revocations_total {from} → {to}",
  "event.detail.snapshot":
    "{role} v{version} · {cells} cells · {routes} routes · {leases} active leases · {revocations} revocations",
  "event.detail.telemetry":
    "{active} active leases · {records} lease records loaded",
  "event.detail.actionDrain":
    "POST /v1/admin/cells/{cell}/drain → draining={draining} · notified_cell={notified}{suffix}",
  "event.detail.actionDrainFailed": "drain failed · {message}",
  "event.detail.actionRevoke":
    "POST /v1/admin/revoke {field} → revoked={revoked} · leases={leases} · notified_cells={notified} · kicked_splices={kicked}",
  "event.detail.actionRevokeFailed": "revoke failed · {message}",
} as const;

export type MessageKey = keyof typeof en;

const zhCN: Record<MessageKey, string> = {
  "common.sameOrigin": "同源",
  "common.close": "关闭",
  "common.cancel": "取消",
  "common.optional": "可选",
  "common.epochShort": "纪元 {epoch}",
  "common.unknown": "未知",
  "common.unrouted": "未路由",
  "common.healthy": "健康",
  "common.draining": "排空中",
  "common.unhealthy": "异常",
  "common.active": "活跃",
  "common.revoked": "已吊销",
  "common.cell": "CELL",
  "common.endpoint": "端点",
  "common.lease": "租约",
  "common.director": "DIRECTOR",
  "common.leaseLower": "租约 {id}",
  "common.endpointLower": "端点 {id}",

  "env.localCluster": "本地集群",
  "env.localDirectorSameOrigin": "本地 Director（同源）",
  "env.errorProtocol": "Director 基础地址必须以 http:// 或 https:// 开头",
  "env.errorInvalid": "请输入有效的 Director 基础地址",

  "language.label": "界面语言",
  "language.chinese": "中文",
  "language.english": "EN",
  "language.switchToChinese": "切换为中文界面",
  "language.switchToEnglish": "切换为英文界面",

  "app.documentTitle": "Fast Relay · NOC 遥测控制室",

  "login.kicker": "FAST RELAY · DIRECTOR 控制台",
  "login.title": "NOC 遥测控制室",
  "login.copy":
    "将此控制台连接到任意 fast-relay Director。凭据仅保留在当前会话，并只会发送给所选 Director 的管理 API。",
  "login.baseUrlLabel": "DIRECTOR 基础地址",
  "login.baseUrlPlaceholder": "同源 · 或 http://127.0.0.1:19480",
  "login.secretTab": "管理密钥",
  "login.jwtTab": "管理 JWT",
  "login.secretPlaceholder": "运维管理员密钥",
  "login.errorEmpty": "请先输入管理密钥或管理 JWT 再进行认证。",
  "login.verifying": "正在验证凭据…",
  "login.submit": "认证登录",
  "login.footerCapability": "ES256 能力平面",
  "login.footerDesktop": "桌面端 v{version} · {platform}",
  "login.footerOps": "DIRECTOR 控制台 · 运维室",
  "login.toastConnected": "已连接到 {base}",

  "connection.title": "Director 连接管理",
  "connection.description":
    "为独立网页端和 Electron 桌面端保存多个集群地址。切换集群后需针对所选 Director 重新认证。",
  "connection.currentLink": "当前连接",
  "connection.savedEnvironments": "已保存环境",
  "connection.empty": "尚未保存环境，请在下方添加。",
  "connection.active": "当前",
  "connection.connect": "连接",
  "connection.deleteAria": "删除 {name}",
  "connection.addEnvironment": "添加环境",
  "connection.namePlaceholder": "staging-noc",
  "connection.nameAria": "环境名称",
  "connection.baseUrlAria": "Director 基础地址",
  "connection.save": "保存",

  "topbar.directorLink": "DIRECTOR 链路",
  "topbar.connectionAria": "Director 连接环境",
  "topbar.connectionTooltip": "切换集群、保存 Director 基础地址，或连接远程控制平面。",
  "topbar.commands": "命令",
  "topbar.openPaletteAria": "打开命令面板",
  "topbar.pollingCadenceAria": "轮询频率",
  "topbar.cadenceSeconds": "{seconds}秒",
  "topbar.pause": "暂停",
  "topbar.refreshAria": "立即刷新",
  "topbar.refreshTooltip": "清除缓存查询并立即重新获取全部遥测数据",
  "topbar.adminSecret": "管理密钥",
  "topbar.adminJwt": "管理 JWT",
  "topbar.operator": "运维员",
  "topbar.exit": "退出",
  "topbar.switchedTo": "已切换至 {base} · 请重新认证以继续",
  "topbar.savedEnvironment": "已保存环境 {name}",
  "topbar.pollingPaused": "实时轮询已暂停",
  "topbar.pollingResumed": "实时轮询已恢复 · 每 2 秒",
  "topbar.telemetryDegraded": "遥测降级",

  "error.http": "{message}（HTTP {status}）",
  "error.clientNotConnected": "Director 客户端尚未连接",

  "kpi.aria": "关键指标",
  "kpi.activeSplices": "活跃连接",
  "kpi.relayingCiphertext": "正在转发密文",
  "kpi.relayThroughput": "中继吞吐",
  "kpi.totalRelayed": "累计中继 {total} B",
  "kpi.activeLeases": "活跃租约",
  "kpi.shortTtlGrants": "短时 ES256 授权",
  "kpi.cellsOnline": "在线 Cell",
  "kpi.capacitySplices": "容量 {capacity} 连接",
  "kpi.routesControls": "路由与控制链路",
  "kpi.hostControlLinks": "{controls} 条宿主控制链路",
  "kpi.revocations": "吊销拦截",
  "kpi.kickedSplices": "累计踢除 {kicked} 连接",

  "topology.realTimeFabric": "实时转发网络",
  "topology.title": "实时拓扑矩阵",
  "topology.statCells": "CELL {healthy}/{total}",
  "topology.statRoutes": "路由 {count}",
  "topology.statSplices": "连接 {count}",
  "topology.statLeases": "租约 {count}",
  "topology.streamPaused": "数据流已暂停",
  "topology.live": "实时 {seconds} 秒",
  "topology.loading": "正在加载 Director 遥测…",
  "topology.empty": "尚未有 Cell 注册到此 Director。",
  "topology.svgAria": "实时中继拓扑",
  "topology.directorNodeAria": "Director 控制面节点",
  "topology.controlPlaneKicker": "控制面 · CONTROL PLANE",
  "topology.controlPlaneTag": "DIRECTOR · 仅路由与鉴权",
  "topology.directorControlSub": "控制面 · 路由 / 签票 / 心跳 · 不经业务流量",
  "topology.dataPlaneTag": "数据面 · 端到端加密",
  "topology.columnClients": "客户端 / 活跃租约",
  "topology.columnCells": "中继节点 (Cells · 密文盲转发)",
  "topology.columnEndpoints": "内网宿主机端点",
  "topology.blindRelay": "密文盲转发",
  "topology.leaseAria": "客户端租约 {id} · {subject} → {endpoint}",
  "topology.leaseMeta": "租约 {id} → {endpoint}",
  "topology.leaseTtl": "剩余 {ttl}",
  "topology.moreLeases": "+{count} 条租约",
  "topology.endpointStateActive": "活跃",
  "topology.endpointStateIdle": "待命",
  "topology.directorMeta": "v{version} · {routes} 条路由 · {leases} 个租约",
  "topology.cellAria": "Cell 节点 {id}",
  "topology.cellSub": "{status} · 纪元 {epoch}",
  "topology.splices": "连接 {active}/{capacity}",
  "topology.endpointCount": "{count} 端点",
  "topology.endpointAria": "端点 {id}",
  "topology.endpointSub": "路由 → {cell} · 纪元 {epoch}",
  "topology.legendHealthy": "健康",
  "topology.legendDraining": "排空中",
  "topology.legendUnhealthy": "异常",
  "topology.legendActive": "活跃流量",
  "topology.legendHint": "点击 Director / CELL / 端点 / 租约查看详情",

  "detail.aria": "资源明细表",
  "detail.cells": "CELL 节点",
  "detail.routes": "路由",
  "detail.activeLeases": "活跃租约",
  "detail.filterCells": "筛选 Cell",
  "detail.filterCellsAria": "筛选 Cell",
  "detail.filterRoutes": "筛选路由",
  "detail.filterRoutesAria": "筛选路由",
  "detail.filterLeases": "筛选租约",
  "detail.filterLeasesAria": "筛选租约",
  "detail.colCellState": "CELL / 状态",
  "detail.colLoad": "负载",
  "detail.colEp": "端点",
  "detail.colEndpoint": "端点",
  "detail.colCell": "CELL",
  "detail.colEpoch": "纪元",
  "detail.colLeaseRoute": "租约 / 路由",
  "detail.colSubjectExpiry": "主体 / 到期",
  "detail.emptyCells": "没有匹配的 CELL",
  "detail.emptyRoutes": "没有匹配的路由",
  "detail.emptyLeases": "没有匹配的租约",
  "detail.selectCellAria": "选择 Cell {id}",
  "detail.selectRouteAria": "选择路由 {id}",
  "detail.selectLeaseAria": "选择租约 {id}",
  "detail.drainAria": "排空 {id}",
  "detail.draining": "排空中",
  "detail.drain": "排空",
  "detail.revokeEndpointAria": "吊销端点 {id}",
  "detail.revokeLeaseAria": "吊销租约 {id}",
  "detail.revoke": "吊销",
  "detail.stickyRoute": "粘性路由",
  "detail.expiry": "到期 {clock} · 剩余 {ttl}",

  "inspector.nodeInspector": "节点检查器",
  "inspector.aria": "节点检查器",
  "inspector.header": "节点检查器",
  "inspector.titleDirector": "DIRECTOR 总览",
  "inspector.titleCell": "CELL 遥测",
  "inspector.titleEndpoint": "端点路由",
  "inspector.titleLease": "活跃租约",
  "inspector.closeAria": "关闭检查器",
  "inspector.directorOnline": "在线",
  "inspector.directorOffline": "离线",
  "inspector.directorDetails": "控制面总览",
  "inspector.directorCopy":
    "Director 仅负责路由、租约签发与心跳中继，端到端加密的业务流量不经过控制面。",
  "inspector.directorHealthyCells": "健康 CELL",
  "inspector.directorRoutes": "路由",
  "inspector.directorLeases": "活跃租约",
  "inspector.directorVersion": "版本",
  "inspector.directorCellsList": "已注册 CELL",
  "inspector.directorNoCells": "暂无注册 CELL",
  "inspector.identityDirectorSub": "控制面 · {role} · v{version}",
  "inspector.identityCellSub": "{url} · 纪元 {epoch}",
  "inspector.identityEndpointSub": "路由 → {cell} · 纪元 {epoch}",
  "inspector.identityLeaseSub": "{endpoint} → {cell} · {subject}",
  "inspector.leaseMissingSub": "活跃状态快照中已无此租约",
  "inspector.cellDetails": "CELL 详情",
  "inspector.lastBeat": "最近心跳 {age}",
  "inspector.activeSplices": "活跃连接",
  "inspector.capacity": "容量",
  "inspector.endpoints": "端点数量",
  "inspector.epoch": "纪元",
  "inspector.loadFactor": "负载率",
  "inspector.registeredEndpoints": "已注册端点",
  "inspector.noEndpoints": "尚未注册端点",
  "inspector.drainCell": "排空 CELL",
  "inspector.drainCopy":
    "新的解析请求将不再路由到此 Cell。活跃连接会在可选宽限期结束后关闭。",
  "inspector.deadlineMs": "DEADLINE_MS（毫秒）",
  "inspector.working": "处理中…",
  "inspector.drainCellButton": "排空 CELL",
  "inspector.secondConfirm": "需要二次确认",
  "inspector.drainConfirmBefore": "确认将 ",
  "inspector.drainConfirmAfter": " 标记为排空",
  "inspector.drainConfirmGrace": "（宽限期 {ms} ms）？",
  "inspector.drainConfirmImmediate": "（立即生效）？",
  "inspector.draining": "正在排空…",
  "inspector.confirmDrain": "确认排空",
  "inspector.routeState": "路由状态",
  "inspector.activeLeaseCount": "{count} 个活跃租约",
  "inspector.primaryCell": "主 Cell",
  "inspector.routingEpoch": "路由纪元",
  "inspector.linkState": "链路状态",
  "inspector.leaseDetails": "租约详情",
  "inspector.expiryMeta": "到期 {clock} · 剩余 {ttl}",
  "inspector.subject": "主体",
  "inspector.cell": "CELL",
  "inspector.endpoint": "端点",
  "inspector.epochLabel": "纪元",
  "inspector.issued": "签发时间",
  "inspector.expires": "到期时间",
  "inspector.leaseGone": "该租约已不在当前活跃快照中，可能已被吊销或已过期。",
  "inspector.activeLeasesOnCell": "此 CELL 上的活跃租约",
  "inspector.leaseCount": "{count} 个租约",
  "inspector.activeLeases": "活跃租约",
  "inspector.revokeEndpoint": "吊销端点",
  "inspector.revokeEndpointCopy":
    "终止所有 Cell 上绑定到此端点的租约和进行中的连接。",
  "inspector.reason": "原因",
  "inspector.revokeEndpointButton": "吊销端点",
  "inspector.revokeEndpointConfirmBefore": "确认吊销 ",
  "inspector.revokeEndpointConfirmAfter": " 并踢除所有 Cell 上的活跃连接？",
  "inspector.revoking": "正在吊销…",
  "inspector.confirmRevoke": "确认吊销",
  "inspector.revokeLease": "吊销租约",
  "inspector.revokeLeaseCopy":
    "吊销此短时租约，并踢除所属 Cell 上进行中的连接。",
  "inspector.revokeLeaseButton": "吊销租约",
  "inspector.revokeLeaseConfirmBefore": "确认吊销租约 ",
  "inspector.revokeLeaseConfirmAfter": " 并踢除其活跃连接？",
  "inspector.feedbackFailed": "操作失败",
  "inspector.feedbackDrainAck": "排空已确认",
  "inspector.feedbackCell": "CELL",
  "inspector.feedbackDraining": "排空中",
  "inspector.feedbackNotifiedCell": "已通知 CELL",
  "inspector.feedbackRevokeTitle": "吊销完成 · {target}",
  "inspector.feedbackRevoked": "已吊销",
  "inspector.feedbackLeases": "租约数",
  "inspector.feedbackNotifiedCells": "已通知 CELL",
  "inspector.feedbackKickedSplices": "已踢除连接",
  "inspector.revokeTargetLease": "租约 {id}",
  "inspector.revokeTargetEndpoint": "端点 {id}",
  "inspector.leaseRowsEmpty": "此资源上没有活跃租约。",
  "inspector.leaseRowMeta": "{endpoint} · {subject} · 到期 {clock}",
  "inspector.revoke": "吊销",
  "inspector.deadlineError": "deadline_ms 必须为非负整数",

  "workbench.tabEvents": "实时事件流",
  "workbench.tabMetrics": "Prometheus 趋势",
  "workbench.tabApi": "管理 API 调试台",
  "workbench.filterEvents": "筛选事件",
  "workbench.filterEventsAria": "筛选事件",
  "workbench.clearFeed": "清空事件流",
  "workbench.metricsViewAria": "指标视图",
  "workbench.trends": "趋势",
  "workbench.parsedMetrics": "已解析指标",
  "workbench.rawMetrics": "原始 /metrics",
  "workbench.window": "窗口 {count}",
  "workbench.paused": "已暂停",
  "workbench.live": "实时 {seconds} 秒",
  "workbench.sync": "同步 {age}",
  "workbench.awaitingSample": "等待采样",
  "workbench.recorded": "已记录 {count}",
  "workbench.clearLog": "清空日志",
  "workbench.feedCleared": "事件流已清空 — 等待变更",
  "workbench.noEventsMatch": "没有匹配筛选条件的事件",
  "workbench.eventFeedAria": "实时事件流",
  "workbench.chartActiveSplices": "活跃连接",
  "workbench.chartGauge": "瞬时值",
  "workbench.chartThroughput": "转发吞吐",
  "workbench.chartThroughputSub": "B/s · 增量计数",
  "workbench.chartResolve": "解析请求",
  "workbench.chartCounter": "累计计数",
  "workbench.chartRateLimit": "限流拦截",
  "workbench.chartDrains": "排空操作",
  "workbench.chartRevocations": "吊销 / 踢除",
  "workbench.chartKicked": "已踢除 {count}",
  "workbench.colMetric": "指标",
  "workbench.colLabels": "标签",
  "workbench.colValue": "数值",
  "workbench.colSource": "来源",
  "workbench.metricsEmpty": "正在等待 /metrics 与 Cell 抓取数据",
  "workbench.rawEmpty": "正在等待 /metrics 抓取…",
  "workbench.noApiCalls": "暂无 API 调用记录",
  "workbench.copied": "已复制",
  "workbench.copyJson": "复制 JSON",
  "workbench.requestBody": "请求体",
  "workbench.responseLabel": "响应 {kind}",
  "workbench.responseTextKind": "文本",
  "workbench.responseJsonKind": "JSON",
  "workbench.selectRequest": "选择一条已记录的请求",

  "palette.title": "命令面板",
  "palette.aria": "命令面板",
  "palette.placeholder": "搜索 Cell、端点、租约，或排空 / 吊销 / 刷新…",
  "palette.empty": "没有匹配的命令或资源",
  "palette.groupOperations": "操作",
  "palette.groupCells": "CELL 节点",
  "palette.groupEndpoints": "端点",
  "palette.groupLeases": "活跃租约",
  "palette.kindAction": "操作",
  "palette.navigate": "选择",
  "palette.run": "执行",
  "palette.close": "关闭",
  "palette.engine": "cmdk · 模糊命令引擎",
  "palette.refreshLabel": "刷新",
  "palette.refreshMeta": "清除缓存并重新获取 /v1/admin/status、/metrics、/healthz 与 Cell 指标",
  "palette.refreshKeywords": "刷新 重载 快照 遥测 reload refresh snapshot telemetry",
  "palette.pauseLabel": "暂停 / 恢复轮询",
  "palette.pauseResumeMeta": "恢复实时轮询（每 2 秒）",
  "palette.pausePauseMeta": "暂停实时轮询（当前每 {seconds} 秒）",
  "palette.pauseKeywords": "暂停 恢复 实时 轮询 频率 pause resume live stream polling cadence",
  "palette.environmentLabel": "切换 Director 环境",
  "palette.environmentKeywords": "集群 连接 已保存环境 Director 地址 clusters connections saved environments base url",
  "palette.languageLabel": "切换界面语言",
  "palette.languageMetaEnglish": "Interface language: English → 中文",
  "palette.languageMetaChinese": "界面语言：中文 → English",
  "palette.languageKeywords": "语言 中文 英文 切换 language locale chinese english",
  "palette.cellLabel": "CELL {id}",
  "palette.cellMeta": "{status} · {splices}/{capacity} 连接 · 纪元 {epoch}",
  "palette.cellKeywords": "{id} {endpoints} 查看 inspect",
  "palette.drainLabel": "排空 {id}",
  "palette.drainMeta": "POST /v1/admin/cells/{id}/drain · 新解析将绕开此节点",
  "palette.drainKeywords": "排空 {id} cell drain",
  "palette.endpointLabel": "端点 {id}",
  "palette.endpointMeta": "路由 → {cell} · 纪元 {epoch}",
  "palette.endpointKeywords": "查看 {id} 路由 route inspect",
  "palette.revokeEndpointLabel": "吊销 {id}",
  "palette.revokeEndpointMeta": "POST /v1/admin/revoke · endpoint_id={id}",
  "palette.revokeEndpointKeywords": "吊销 端点 revoke endpoint {id}",
  "palette.leaseLabel": "租约 {id}",
  "palette.leaseMeta": "{endpoint} → {cell} · {subject}",
  "palette.leaseKeywords": "{id} {endpoint} {subject} 查看 inspect 租约 lease",
  "palette.revokeLeaseLabel": "吊销 {id}",
  "palette.revokeLeaseMeta": "POST /v1/admin/revoke · lease_id={id}",
  "palette.revokeLeaseKeywords": "吊销 租约 revoke lease {id} {endpoint}",

  "shortcut.palette": "命令面板",
  "shortcut.select": "选择",
  "shortcut.drain": "排空",
  "shortcut.revoke": "吊销",
  "shortcut.filter": "筛选",
  "shortcut.close": "关闭",
  "shortcut.counts": "{events} 条事件 · {apiCalls} 次 API 调用",

  "toast.drainSuccess": "排空 {cell} 已受理 · 已通知={notified}",
  "toast.drainFailed": "排空 {cell} 失败：{message}",
  "toast.revokeSuccess": "吊销 {target} · 租约={leases} 踢除连接={kicked}",
  "toast.revokeFailed": "吊销失败：{message}",

  "event.kind.system": "系统",
  "event.kind.cell": "Cell",
  "event.kind.route": "路由",
  "event.kind.lease": "租约",
  "event.kind.action": "操作",
  "event.code.CELL_ONLINE": "CELL 上线",
  "event.code.CELL_DRAIN": "CELL 排空",
  "event.code.CELL_UNDRAIN": "CELL 恢复",
  "event.code.CELL_HEALTHY": "CELL 恢复健康",
  "event.code.CELL_UNHEALTHY": "CELL 异常",
  "event.code.CELL_EPOCH": "CELL 纪元变更",
  "event.code.SPLICE_OPEN": "连接建立",
  "event.code.SPLICE_CLOSE": "连接关闭",
  "event.code.CONTROLS_SYNC": "控制链路同步",
  "event.code.HEARTBEAT": "心跳",
  "event.code.CELL_OFFLINE": "CELL 离线",
  "event.code.ROUTE_ADD": "路由新增",
  "event.code.ROUTE_MOVE": "路由迁移",
  "event.code.ROUTE_EPOCH": "路由纪元变更",
  "event.code.ROUTE_REMOVE": "路由移除",
  "event.code.LEASE_ISSUED": "租约签发",
  "event.code.LEASE_REVOKED": "租约已吊销",
  "event.code.LEASE_EXPIRED": "租约已过期",
  "event.code.REVOCATION": "吊销计数变更",
  "event.code.SNAPSHOT": "状态快照",
  "event.code.TELEMETRY": "遥测",
  "event.code.API_DRAIN": "API 排空",
  "event.code.API_REVOKE": "API 吊销",
  "event.code.API_ERROR": "API 错误",
  "event.detail.cellOnline":
    "{url} · 容量 {capacity} · 纪元 {epoch} · {controls} 条控制链路",
  "event.detail.cellDrain":
    "已接受排空 · {activeSplices} 条活跃连接 · 容量 {capacity}",
  "event.detail.cellUndrain": "CELL 已恢复参与轮转",
  "event.detail.cellHealthy": "心跳窗口已恢复",
  "event.detail.cellUnhealthy": "心跳超时",
  "event.detail.cellEpoch": "纪元 {from} → {to}",
  "event.detail.spliceChanged":
    "活跃连接 {from} → {to} · {endpoints} 个端点",
  "event.detail.controlsSync": "已注册 {count} 条控制链路{list}",
  "event.detail.heartbeat":
    "心跳 +{delta}ms · {active}/{capacity} 连接 · 时刻 {clock}",
  "event.detail.cellOffline": "已从 Director 路由中移除 · 丢失 {controls} 条控制链路",
  "event.detail.routeAdd": "→ {cell} · 纪元 {epoch}",
  "event.detail.routeMove":
    "{fromCell} → {toCell} · 纪元 {fromEpoch} → {toEpoch}",
  "event.detail.routeEpoch": "纪元 {from} → {to} · CELL {cell}",
  "event.detail.routeRemove": "原路由至 {cell} · 纪元 {epoch}",
  "event.detail.leaseIssued": "{endpoint} → {cell} · {subject} · 剩余 {ttl}",
  "event.detail.leaseRevoked":
    "{endpoint} → {cell} · {subject} · 已踢除 · 吊销计数 {from} → {to}",
  "event.detail.leaseExpired": "{endpoint} → {cell} · {subject} · 租约到期",
  "event.detail.revocation": "revocations_total {from} → {to}",
  "event.detail.snapshot":
    "{role} v{version} · {cells} 个 CELL · {routes} 条路由 · {leases} 个活跃租约 · {revocations} 次吊销",
  "event.detail.telemetry": "{active} 个活跃租约 · 已加载 {records} 条租约记录",
  "event.detail.actionDrain":
    "POST /v1/admin/cells/{cell}/drain → draining={draining} · notified_cell={notified}{suffix}",
  "event.detail.actionDrainFailed": "排空失败 · {message}",
  "event.detail.actionRevoke":
    "POST /v1/admin/revoke {field} → revoked={revoked} · leases={leases} · notified_cells={notified} · kicked_splices={kicked}",
  "event.detail.actionRevokeFailed": "吊销失败 · {message}",
};

const dictionaries: Record<Locale, Record<MessageKey, string>> = {
  en,
  "zh-CN": zhCN,
};

export function detectLocale(): Locale {
  try {
    const stored = window.localStorage.getItem(LOCALE_STORAGE_KEY);
    if (stored === "zh-CN" || stored === "en") {
      return stored;
    }
  } catch {
    // Storage may be unavailable in hardened browser contexts.
  }
  if (typeof navigator !== "undefined") {
    const language = (navigator.language ?? "").toLowerCase();
    if (language.startsWith("zh")) {
      return "zh-CN";
    }
  }
  return "en";
}

export function persistLocale(locale: Locale): void {
  try {
    window.localStorage.setItem(LOCALE_STORAGE_KEY, locale);
  } catch {
    // Ignore storage failures.
  }
}

export function translate(
  locale: Locale,
  key: MessageKey,
  params?: MessageParams,
): string {
  const template = dictionaries[locale][key] ?? en[key];
  if (!params) {
    return template;
  }
  return template.replace(/\{(\w+)\}/g, (match, name: string) => {
    const value = params[name];
    return value === undefined ? match : String(value);
  });
}

export interface I18nContextValue {
  locale: Locale;
  setLocale: (locale: Locale) => void;
  toggleLocale: () => void;
  t: (key: MessageKey, params?: MessageParams) => string;
}

const I18nContext = createContext<I18nContextValue | null>(null);

export function I18nProvider({ children }: { children: ReactNode }) {
  const [locale, setLocaleState] = useState<Locale>(() => detectLocale());

  useEffect(() => {
    document.documentElement.lang = locale;
    document.title = translate(locale, "app.documentTitle");
  }, [locale]);

  useEffect(() => {
    const onStorage = (event: StorageEvent) => {
      if (
        event.key === LOCALE_STORAGE_KEY &&
        (event.newValue === "zh-CN" || event.newValue === "en")
      ) {
        setLocaleState(event.newValue);
      }
    };
    window.addEventListener("storage", onStorage);
    return () => window.removeEventListener("storage", onStorage);
  }, []);

  const setLocale = useCallback((next: Locale) => {
    setLocaleState(next);
    persistLocale(next);
  }, []);

  const toggleLocale = useCallback(() => {
    setLocaleState((current) => {
      const next: Locale = current === "zh-CN" ? "en" : "zh-CN";
      persistLocale(next);
      return next;
    });
  }, []);

  const value = useMemo<I18nContextValue>(
    () => ({
      locale,
      setLocale,
      toggleLocale,
      t: (key, params) => translate(locale, key, params),
    }),
    [locale, setLocale, toggleLocale],
  );

  return <I18nContext.Provider value={value}>{children}</I18nContext.Provider>;
}

export function useI18n(): I18nContextValue {
  const context = useContext(I18nContext);
  if (!context) {
    throw new Error("useI18n must be used inside I18nProvider");
  }
  return context;
}

const EVENT_CODE_KEYS: Record<EventCode, MessageKey> = {
  CELL_ONLINE: "event.code.CELL_ONLINE",
  CELL_DRAIN: "event.code.CELL_DRAIN",
  CELL_UNDRAIN: "event.code.CELL_UNDRAIN",
  CELL_HEALTHY: "event.code.CELL_HEALTHY",
  CELL_UNHEALTHY: "event.code.CELL_UNHEALTHY",
  CELL_EPOCH: "event.code.CELL_EPOCH",
  SPLICE_OPEN: "event.code.SPLICE_OPEN",
  SPLICE_CLOSE: "event.code.SPLICE_CLOSE",
  CONTROLS_SYNC: "event.code.CONTROLS_SYNC",
  HEARTBEAT: "event.code.HEARTBEAT",
  CELL_OFFLINE: "event.code.CELL_OFFLINE",
  ROUTE_ADD: "event.code.ROUTE_ADD",
  ROUTE_MOVE: "event.code.ROUTE_MOVE",
  ROUTE_EPOCH: "event.code.ROUTE_EPOCH",
  ROUTE_REMOVE: "event.code.ROUTE_REMOVE",
  LEASE_ISSUED: "event.code.LEASE_ISSUED",
  LEASE_REVOKED: "event.code.LEASE_REVOKED",
  LEASE_EXPIRED: "event.code.LEASE_EXPIRED",
  REVOCATION: "event.code.REVOCATION",
  SNAPSHOT: "event.code.SNAPSHOT",
  TELEMETRY: "event.code.TELEMETRY",
  API_DRAIN: "event.code.API_DRAIN",
  API_REVOKE: "event.code.API_REVOKE",
  API_ERROR: "event.code.API_ERROR",
};

const EVENT_KIND_KEYS: Record<EventKind, MessageKey> = {
  system: "event.kind.system",
  cell: "event.kind.cell",
  route: "event.kind.route",
  lease: "event.kind.lease",
  action: "event.kind.action",
};

export function eventCodeLabel(code: EventCode, locale: Locale): string {
  return translate(locale, EVENT_CODE_KEYS[code]);
}

export function eventKindLabel(kind: EventKind, locale: Locale): string {
  return translate(locale, EVENT_KIND_KEYS[kind]);
}

export function eventDetailText(
  event: Pick<LiveEvent, "detailKey" | "detailParams">,
  locale: Locale,
): string {
  return translate(locale, event.detailKey, event.detailParams);
}

export function localizedEnvironmentName(name: string, locale: Locale): string {
  if (name === "Local Cluster") {
    return translate(locale, "env.localCluster");
  }
  if (name === "Local Director (same-origin)") {
    return translate(locale, "env.localDirectorSameOrigin");
  }
  return name;
}
