import { useCallback, useEffect, useMemo, useRef, useState } from "react";
import type { FormEvent } from "react";
import { useMutation, useQuery, useQueryClient } from "@tanstack/react-query";
import {
  Activity,
  ArrowDownUp,
  Ban,
  Boxes,
  ChevronDown,
  Command,
  Gauge,
  KeyRound,
  Layers,
  LineChart,
  LogOut,
  Network,
  RefreshCw,
  Route,
  Server,
  ShieldCheck,
  TerminalSquare,
} from "lucide-react";
import { toast } from "sonner";
import type {
  AdminCreatePairInviteRequest,
  AdminStatusResponse,
  DeviceRevokeResponse,
  DeviceView,
  DrainRequest,
  DrainResponse,
  RevokeResponse,
} from "./generated";
import type { ApiCall, AuthCredential, AuthKind } from "./api";
import { ApiError, DirectorClient } from "./api";
import { BottomDock, type DockTabSpec } from "./components/BottomDock";
import { CommandPalette, type PaletteEntry } from "./components/CommandPalette";
import { ConnectionDialog } from "./components/ConnectionDialog";
import { DetailTables } from "./components/DetailTables";
import { DevicesPanel } from "./components/DevicesPanel";
import { Inspector } from "./components/Inspector";
import { InspectorDock } from "./components/InspectorDock";
import { LanguageToggle } from "./components/LanguageToggle";
import { PairInviteDialog } from "./components/PairInviteDialog";
import { RevokeDeviceDialog } from "./components/RevokeDeviceDialog";
import { Topology } from "./components/Topology";
import { Workbench } from "./components/Workbench";
import { Tooltip, TooltipContent, TooltipTrigger } from "./components/ui/tooltip";
import { createDiffState, diffStatus, type DiffState, type EventDraft, type LiveEvent } from "./events";
import { localizedEnvironmentName, translate, useI18n, type Locale } from "./i18n";
import {
  clearSession,
  describeBaseUrl,
  loadEnvironments,
  loadSelectedBaseUrl,
  loadStoredSession,
  normalizeBaseUrl,
  saveEnvironments,
  saveSelectedBaseUrl,
  saveSession,
  upsertEnvironment,
  type DirectorEnvironment,
} from "./environments";
import { getDesktopBridge } from "./desktop";
import {
  DOCK_LAYOUT_STORAGE_KEY,
  DOCK_MIN_HEIGHT,
  STAGE_MIN_HEIGHT,
  isTablePanel,
  parseDockLayout,
  selectDockTab,
  toggleDockMode,
  type DockLayout,
} from "./dockLayout";
import { DEFAULT_DRAIN_GRACE_MS, formatGraceSeconds } from "./drainForm";
import { formatBytesRate, formatClock, formatCompact, formatCount } from "./format";
import { cellLeaseSummary } from "./linkState";
import { isDeviceRevoked, knownEndpoints } from "./pairing";
import { matchesFilter } from "./fuzzy";
import {
  appendMetricSample,
  buildRawScrape,
  mergeDirectorWithCells,
  parsePrometheus,
  parsePrometheusRows,
  type MetricSample,
  type PrometheusRow,
} from "./metrics";
import type { CellMetricView, LowerTab, Selection, TablePanel } from "./types";

const API_LOG_LIMIT = 120;
const EVENT_LIMIT = 240;
// The stylesheet sizes the stage and the dock from the same limits the resize sash clamps to.
const STAGE_SPLIT_LIMITS = {
  "--stage-min-height": `${STAGE_MIN_HEIGHT}px`,
  "--dock-min-height": `${DOCK_MIN_HEIGHT}px`,
} as React.CSSProperties;

function loadDockLayout(): DockLayout {
  try {
    return parseDockLayout(localStorage.getItem(DOCK_LAYOUT_STORAGE_KEY));
  } catch (error) {
    console.warn("console: dock layout storage is unreadable, using defaults", error);
    return parseDockLayout(null);
  }
}

function loadInitialBaseUrl(): string {
  const session = loadStoredSession();
  if (session) {
    return session.baseUrl;
  }
  return loadSelectedBaseUrl();
}

function loadInitialAuth(): AuthCredential | null {
  const session = loadStoredSession();
  if (!session) {
    return null;
  }
  return { kind: session.kind, value: session.value };
}

function errorText(error: unknown, locale: Locale): string {
  if (error instanceof ApiError) {
    return translate(locale, "error.http", {
      message: error.message,
      status: error.status,
    });
  }
  return error instanceof Error ? error.message : String(error);
}

interface MetricsBundle {
  directorRaw: string;
  cellScrapes: Array<{ cellId: string; text: string }>;
  parsed: ReturnType<typeof parsePrometheus>;
  rows: PrometheusRow[];
  rawMetrics: string;
}

export default function App() {
  const { locale, t, toggleLocale } = useI18n();
  const queryClient = useQueryClient();
  const desktop = getDesktopBridge();

  const [baseUrl, setBaseUrl] = useState<string>(() => loadInitialBaseUrl());
  const [auth, setAuth] = useState<AuthCredential | null>(() => loadInitialAuth());
  const [environments, setEnvironments] = useState<DirectorEnvironment[]>(() => loadEnvironments());
  const [authKind, setAuthKind] = useState<AuthKind>("secret");
  const [authInput, setAuthInput] = useState("");
  const [authError, setAuthError] = useState<string | null>(null);
  const [authenticating, setAuthenticating] = useState(false);
  const [connectionOpen, setConnectionOpen] = useState(false);

  const [health, setHealth] = useState<null | { role: string; version: string }>(null);
  const [history, setHistory] = useState<MetricSample[]>([]);
  const [lastSync, setLastSync] = useState<number | null>(null);
  const [pollSeconds, setPollSeconds] = useState<number>(2);
  const [selected, setSelected] = useState<Selection | null>(null);
  const [inviteOpen, setInviteOpen] = useState(false);
  const [revokeTarget, setRevokeTarget] = useState<DeviceView | null>(null);

  const [events, setEvents] = useState<LiveEvent[]>([]);
  const [apiCalls, setApiCalls] = useState<ApiCall[]>([]);
  const [metricRows, setMetricRows] = useState<PrometheusRow[]>([]);
  const [rawMetrics, setRawMetrics] = useState("");
  const [cellMetrics, setCellMetrics] = useState<Record<string, CellMetricView>>({});
  const [filters, setFilters] = useState<Record<TablePanel, string>>({
    cells: "",
    routes: "",
    leases: "",
  });
  const [dockLayout, setDockLayout] = useState<DockLayout>(loadDockLayout);
  const [lastTablePanel, setLastTablePanel] = useState<TablePanel>("cells");
  const [paletteOpen, setPaletteOpen] = useState(false);
  // Keyboard row navigation keeps acting on the last table shown while the dock shows a log.
  const activePanel = isTablePanel(dockLayout.tab) ? dockLayout.tab : lastTablePanel;

  const prevStatusRef = useRef<AdminStatusResponse | null>(null);
  const diffStateRef = useRef<DiffState>(createDiffState());
  const eventIdRef = useRef(1);
  const cellMetricsPrevRef = useRef<{
    at: number;
    totals: Record<string, number>;
  } | null>(null);

  const pushEvent = useCallback((draft: EventDraft) => {
    const event: LiveEvent = { id: eventIdRef.current++, ...draft };
    setEvents((current) => [event, ...current].slice(0, EVENT_LIMIT));
  }, []);

  useEffect(() => {
    if (isTablePanel(dockLayout.tab)) {
      setLastTablePanel(dockLayout.tab);
    }
  }, [dockLayout.tab]);

  useEffect(() => {
    try {
      localStorage.setItem(DOCK_LAYOUT_STORAGE_KEY, JSON.stringify(dockLayout));
    } catch (error) {
      console.warn("console: dock layout could not be saved", error);
    }
  }, [dockLayout]);

  const client = useMemo(() => {
    if (!auth) {
      return null;
    }
    return new DirectorClient(baseUrl, auth, (call) => {
      setApiCalls((current) => [call, ...current].slice(0, API_LOG_LIMIT));
    });
  }, [baseUrl, auth]);

  const pollInterval = pollSeconds > 0 ? pollSeconds * 1000 : false;

  const statusQuery = useQuery({
    queryKey: ["director", baseUrl, "status"],
    enabled: client !== null,
    retry: false,
    refetchInterval: pollInterval,
    queryFn: async () => {
      if (!client) {
        throw new Error(t("error.clientNotConnected"));
      }
      return client.status();
    },
  });

  const devicesQuery = useQuery({
    queryKey: ["director", baseUrl, "devices"],
    enabled: client !== null,
    retry: false,
    refetchInterval: pollInterval,
    queryFn: async () => {
      if (!client) {
        throw new Error(t("error.clientNotConnected"));
      }
      return client.listDevices();
    },
  });

  const invitesQuery = useQuery({
    queryKey: ["director", baseUrl, "pairInvites"],
    enabled: client !== null,
    retry: false,
    refetchInterval: pollInterval,
    queryFn: async () => {
      if (!client) {
        throw new Error(t("error.clientNotConnected"));
      }
      return client.listPairInvites();
    },
  });

  const healthQuery = useQuery({
    queryKey: ["director", baseUrl, "health"],
    enabled: client !== null,
    retry: false,
    refetchInterval: pollInterval,
    queryFn: async () => {
      if (!client) {
        throw new Error(t("error.clientNotConnected"));
      }
      return client.health();
    },
  });

  const statusData = statusQuery.data;
  const devices = useMemo(
    () => devicesQuery.data?.devices ?? [],
    [devicesQuery.data],
  );
  const pairInvites = useMemo(
    () => invitesQuery.data?.invites ?? [],
    [invitesQuery.data],
  );
  const cellIdKey = useMemo(
    () =>
      (statusData?.cells ?? [])
        .map((cell) => cell.cell_id)
        .sort()
        .join(","),
    [statusData],
  );

  const metricsQuery = useQuery({
    queryKey: ["director", baseUrl, "metrics", cellIdKey],
    enabled: client !== null && statusData !== undefined,
    retry: false,
    refetchInterval: pollInterval,
    queryFn: async (): Promise<MetricsBundle> => {
      if (!client) {
        throw new Error(t("error.clientNotConnected"));
      }
      const directorRaw = await client.metrics();
      const cellScrapes: Array<{ cellId: string; text: string }> = [];
      if (statusData && statusData.role !== "combined" && statusData.cells.length > 0) {
        const results = await Promise.all(
          statusData.cells.map(async (cell) => {
            try {
              const text = await client.cellMetricsText(cell.cell_id);
              return { cellId: cell.cell_id, text };
            } catch {
              return { cellId: cell.cell_id, text: "" };
            }
          }),
        );
        for (const result of results) {
          if (result.text.length > 0) {
            cellScrapes.push(result);
          }
        }
      }
      const directorMetrics = parsePrometheus(directorRaw);
      const parsed =
        cellScrapes.length > 0
          ? mergeDirectorWithCells(
              directorMetrics,
              cellScrapes.map((scrape) => parsePrometheus(scrape.text)),
            )
          : directorMetrics;
      return {
        directorRaw,
        cellScrapes,
        parsed,
        rows: [
          ...parsePrometheusRows(directorRaw, "director"),
          ...cellScrapes.flatMap((scrape) =>
            parsePrometheusRows(scrape.text, scrape.cellId),
          ),
        ],
        rawMetrics: buildRawScrape(directorRaw, cellScrapes),
      };
    },
  });

  useEffect(() => {
    const nextHealth = healthQuery.data;
    if (nextHealth) {
      setHealth({ role: nextHealth.role, version: nextHealth.version });
    }
  }, [healthQuery.data]);

  useEffect(() => {
    const status = statusQuery.data;
    if (!status) {
      return;
    }
    const now = status.server_time_unix_ms || Date.now();
    const drafts = diffStatus(prevStatusRef.current, status, now, diffStateRef.current);
    prevStatusRef.current = status;
    if (drafts.length > 0) {
      const stamped = drafts.map((draft) => ({
        id: eventIdRef.current++,
        ...draft,
      }));
      setEvents((current) => [...stamped.reverse(), ...current].slice(0, EVENT_LIMIT));
    }
    setLastSync(Date.now());
  }, [statusQuery.data, statusQuery.dataUpdatedAt]);

  useEffect(() => {
    const bundle = metricsQuery.data;
    if (!bundle) {
      return;
    }
    const now = Date.now();
    setHistory((previous) => appendMetricSample(previous, bundle.parsed, now));
    setMetricRows(bundle.rows);
    setRawMetrics(bundle.rawMetrics);
    setLastSync(now);

    const previous = cellMetricsPrevRef.current;
    const totals: Record<string, number> = {};
    const nextCellMetrics: Record<string, CellMetricView> = {};
    for (const scrape of bundle.cellScrapes) {
      const parsed = parsePrometheus(scrape.text);
      totals[scrape.cellId] = parsed.bytesTotal;
      const previousBytes = previous?.totals[scrape.cellId];
      const elapsedSeconds = previous
        ? Math.max((now - previous.at) / 1000, 0.001)
        : 0;
      const bytesRate =
        previous && previousBytes !== undefined
          ? Math.max(0, (parsed.bytesTotal - previousBytes) / elapsedSeconds)
          : 0;
      nextCellMetrics[scrape.cellId] = {
        bytesTotal: parsed.bytesTotal,
        bytesRate,
        controls: parsed.controls,
        splicesCreatedTotal: parsed.splicesCreatedTotal,
      };
    }
    cellMetricsPrevRef.current = { at: now, totals };
    setCellMetrics(nextCellMetrics);
  }, [metricsQuery.data, metricsQuery.dataUpdatedAt]);

  useEffect(() => {
    prevStatusRef.current = null;
    diffStateRef.current = createDiffState();
    eventIdRef.current = 1;
    cellMetricsPrevRef.current = null;
    setCellMetrics({});
  }, [baseUrl, auth]);

  useEffect(() => {
    if (!desktop) {
      return;
    }
    desktop.onOpenCommandPalette(() => setPaletteOpen(true));
  }, [desktop]);

  const resetConsoleState = useCallback(() => {
    setEvents([]);
    setApiCalls([]);
    setHistory([]);
    setSelected(null);
    setLastSync(null);
    setMetricRows([]);
    setRawMetrics("");
    setCellMetrics({});
    cellMetricsPrevRef.current = null;
    setFilters({ cells: "", routes: "", leases: "" });
    setPollSeconds(2);
    setPaletteOpen(false);
    setInviteOpen(false);
    setRevokeTarget(null);
    setHealth(null);
  }, []);

  const refreshNow = useCallback(() => {
    void queryClient.invalidateQueries({ queryKey: ["director", baseUrl] });
  }, [queryClient, baseUrl]);

  const togglePause = useCallback(() => {
    const next = pollSeconds === 0 ? 2 : 0;
    setPollSeconds(next);
    toast.info(next === 0 ? t("topbar.pollingPaused") : t("topbar.pollingResumed"));
  }, [pollSeconds, t]);

  const drainMutation = useMutation({
    mutationFn: async (variables: { cellId: string; request: DrainRequest }) => {
      if (!client) {
        throw new Error(t("error.clientNotConnected"));
      }
      return client.drain(variables.cellId, variables.request);
    },
    onMutate: async (variables) => {
      const queryKey = ["director", baseUrl, "status"] as const;
      await queryClient.cancelQueries({ queryKey });
      const previous = queryClient.getQueryData<AdminStatusResponse>(queryKey);
      if (previous) {
        queryClient.setQueryData<AdminStatusResponse>(queryKey, {
          ...previous,
          cells: previous.cells.map((cell) =>
            cell.cell_id === variables.cellId ? { ...cell, draining: true } : cell,
          ),
        });
      }
      return { previous };
    },
    onSuccess: (response, variables) => {
      const snapshot = queryClient.getQueryData<AdminStatusResponse>([
        "director",
        baseUrl,
        "status",
      ]);
      const summary = cellLeaseSummary(snapshot, variables.cellId, response);
      const graceMs = variables.request.grace_ms ?? undefined;
      pushEvent({
        at: Date.now(),
        kind: "action",
        level: "warn",
        code: "API_DRAIN",
        target: variables.cellId,
        detailKey: "event.detail.actionDrain",
        detailParams: {
          cell: variables.cellId,
          draining: String(response.draining),
          notified: String(response.notified_cell),
          suffix: graceMs === undefined ? "" : ` · grace_ms=${graceMs}`,
        },
      });
      const counts = {
        cell: variables.cellId,
        activeSplices: summary.activeSplices,
        leaseCount: summary.leaseCount,
        staleLeases: summary.staleLeases,
      };
      if (graceMs === 0) {
        toast.success(t("toast.drainRequestedImmediate", counts));
      } else if (graceMs !== undefined) {
        toast.success(
          t("toast.drainRequested", {
            ...counts,
            seconds: formatGraceSeconds(graceMs),
          }),
        );
      } else {
        toast.success(
          t("toast.drainSuccess", {
            ...counts,
            notified: String(response.notified_cell),
          }),
        );
      }
      void queryClient.invalidateQueries({ queryKey: ["director", baseUrl] });
    },
    onError: (error, variables, context) => {
      if (context?.previous) {
        queryClient.setQueryData(
          ["director", baseUrl, "status"],
          context.previous,
        );
      }
      const message = errorText(error, locale);
      pushEvent({
        at: Date.now(),
        kind: "action",
        level: "danger",
        code: "API_ERROR",
        target: variables.cellId,
        detailKey: "event.detail.actionDrainFailed",
        detailParams: { message },
      });
      toast.error(t("toast.drainFailed", { cell: variables.cellId, message }));
      void queryClient.invalidateQueries({ queryKey: ["director", baseUrl] });
    },
  });

  const undrainMutation = useMutation({
    mutationFn: async (cellId: string) => {
      if (!client) {
        throw new Error(t("error.clientNotConnected"));
      }
      return client.undrain(cellId);
    },
    onMutate: async (cellId) => {
      const queryKey = ["director", baseUrl, "status"] as const;
      await queryClient.cancelQueries({ queryKey });
      const previous = queryClient.getQueryData<AdminStatusResponse>(queryKey);
      if (previous) {
        queryClient.setQueryData<AdminStatusResponse>(queryKey, {
          ...previous,
          cells: previous.cells.map((cell) =>
            cell.cell_id === cellId ? { ...cell, draining: false } : cell,
          ),
        });
      }
      return { previous };
    },
    onSuccess: (response, cellId) => {
      pushEvent({
        at: Date.now(),
        kind: "action",
        level: "ok",
        code: "API_UNDRAIN",
        target: cellId,
        detailKey: "event.detail.actionUndrain",
        detailParams: {
          cell: cellId,
          draining: String(response.draining),
          notified: String(response.notified_cell),
        },
      });
      toast.success(
        t("toast.undrainSuccess", {
          cell: cellId,
          notified: String(response.notified_cell),
        }),
      );
      void queryClient.invalidateQueries({ queryKey: ["director", baseUrl] });
    },
    onError: (error, cellId, context) => {
      if (context?.previous) {
        queryClient.setQueryData(
          ["director", baseUrl, "status"],
          context.previous,
        );
      }
      const message = errorText(error, locale);
      pushEvent({
        at: Date.now(),
        kind: "action",
        level: "danger",
        code: "API_ERROR",
        target: cellId,
        detailKey: "event.detail.actionUndrainFailed",
        detailParams: { message },
      });
      if (error instanceof ApiError && error.status === 404) {
        toast.error(t("toast.undrainUnsupported"));
      } else {
        toast.error(t("toast.undrainFailed", { cell: cellId, message }));
      }
      void queryClient.invalidateQueries({ queryKey: ["director", baseUrl] });
    },
  });

  const revokeMutation = useMutation({
    mutationFn: async (target: { endpointId?: string; leaseId?: string; reason: string }) => {
      if (!client) {
        throw new Error(t("error.clientNotConnected"));
      }
      return client.revoke({
        endpoint_id: target.endpointId,
        lease_id: target.leaseId,
        reason: target.reason,
      });
    },
    onSuccess: (response, target) => {
      const targetLabel = target.leaseId
        ? t("common.leaseLower", { id: target.leaseId })
        : t("common.endpointLower", { id: target.endpointId ?? "" });
      const eventTarget = target.leaseId ?? target.endpointId ?? "director";
      pushEvent({
        at: Date.now(),
        kind: "action",
        level: "danger",
        code: "API_REVOKE",
        target: eventTarget,
        detailKey: "event.detail.actionRevoke",
        detailParams: {
          field: target.leaseId ? "lease_id" : "endpoint_id",
          revoked: String(response.revoked),
          leases: response.revoked_leases,
          notified: response.notified_cells,
          kicked: response.kicked_splices,
        },
      });
      toast.success(
        t("toast.revokeSuccess", {
          target: targetLabel,
          leases: response.revoked_leases,
          kicked: response.kicked_splices,
        }),
      );
      const unconfirmed = response.unconfirmed_cells ?? [];
      if (unconfirmed.length > 0) {
        toast.warning(t("toast.revokeUnconfirmed", { cells: unconfirmed.join(", ") }));
      }
      void queryClient.invalidateQueries({ queryKey: ["director", baseUrl] });
    },
    onError: (error, target) => {
      const message = errorText(error, locale);
      const eventTarget = target.leaseId ?? target.endpointId ?? "director";
      pushEvent({
        at: Date.now(),
        kind: "action",
        level: "danger",
        code: "API_ERROR",
        target: eventTarget,
        detailKey: "event.detail.actionRevokeFailed",
        detailParams: { message },
      });
      toast.error(t("toast.revokeFailed", { message }));
    },
  });

  const revokeDeviceMutation = useMutation({
    mutationFn: async (deviceId: string): Promise<DeviceRevokeResponse> => {
      if (!client) {
        throw new Error(t("error.clientNotConnected"));
      }
      return client.revokeDevice(deviceId);
    },
    onSuccess: (response, deviceId) => {
      pushEvent({
        at: Date.now(),
        kind: "action",
        level: response.revoked ? "danger" : "info",
        code: "API_REVOKE_DEVICE",
        target: deviceId,
        detailKey: "event.detail.actionRevokeDevice",
        detailParams: {
          id: deviceId,
          revoked: String(response.revoked),
        },
      });
      if (response.revoked) {
        toast.success(t("toast.revokeDeviceSuccess", { device: deviceId }));
      } else {
        toast.info(t("toast.revokeDeviceAlready", { device: deviceId }));
      }
      void queryClient.invalidateQueries({ queryKey: ["director", baseUrl] });
    },
    onError: (error, deviceId) => {
      const message = errorText(error, locale);
      pushEvent({
        at: Date.now(),
        kind: "action",
        level: "danger",
        code: "API_ERROR",
        target: deviceId,
        detailKey: "event.detail.actionRevokeDeviceFailed",
        detailParams: { id: deviceId, message },
      });
      toast.error(t("toast.revokeDeviceFailed", { device: deviceId, message }));
      void queryClient.invalidateQueries({ queryKey: ["director", baseUrl] });
    },
  });

  const createInviteMutation = useMutation({
    mutationFn: async (
      request: AdminCreatePairInviteRequest,
    ) => {
      if (!client) {
        throw new Error(t("error.clientNotConnected"));
      }
      return client.createPairInvite(request);
    },
    onSuccess: (response) => {
      pushEvent({
        at: Date.now(),
        kind: "action",
        level: "ok",
        code: "API_PAIR_INVITE",
        target: response.invite_id,
        detailKey: "event.detail.actionPairInvite",
        detailParams: {
          role: response.role,
          endpoint: response.endpoint_id,
          invite: response.invite_id,
          expires: formatClock(response.expires_at_unix_ms),
        },
      });
      toast.success(
        t("toast.inviteCreated", {
          role:
            response.role === "host"
              ? t("pairing.roleHost")
              : t("pairing.roleClient"),
          endpoint: response.endpoint_id,
          clock: formatClock(response.expires_at_unix_ms),
        }),
      );
      void queryClient.invalidateQueries({ queryKey: ["director", baseUrl] });
    },
    onError: (error, request) => {
      const message = errorText(error, locale);
      pushEvent({
        at: Date.now(),
        kind: "action",
        level: "danger",
        code: "API_ERROR",
        target: request.endpoint_id,
        detailKey: "event.detail.actionPairInviteFailed",
        detailParams: { message },
      });
      toast.error(t("toast.inviteCreateFailed", { message }));
    },
  });

  const handleDrain = useCallback(
    async (cellId: string, request: DrainRequest): Promise<DrainResponse> =>
      drainMutation.mutateAsync({ cellId, request }),
    [drainMutation],
  );

  const handleUndrain = useCallback(
    async (cellId: string): Promise<DrainResponse> =>
      undrainMutation.mutateAsync(cellId),
    [undrainMutation],
  );

  const handleRevoke = useCallback(
    async (target: {
      endpointId?: string;
      leaseId?: string;
      reason: string;
    }): Promise<RevokeResponse> => revokeMutation.mutateAsync(target),
    [revokeMutation],
  );

  const handleRevokeDevice = useCallback(
    async (deviceId: string): Promise<DeviceRevokeResponse> =>
      revokeDeviceMutation.mutateAsync(deviceId),
    [revokeDeviceMutation],
  );

  const handleCreateInvite = useCallback(
    async (request: AdminCreatePairInviteRequest) =>
      createInviteMutation.mutateAsync(request),
    [createInviteMutation],
  );

  const quickDrain = useCallback(
    (cellId: string) => {
      setSelected({ kind: "cell", id: cellId });
      const cell = statusData?.cells.find((item) => item.cell_id === cellId);
      if (cell?.draining) {
        toast.info(t("toast.drainAlready", { cell: cellId }));
        return;
      }
      void drainMutation
        .mutateAsync({
          cellId,
          request: { grace_ms: DEFAULT_DRAIN_GRACE_MS },
        })
        .catch(() => undefined);
    },
    [drainMutation, statusData, t],
  );

  const quickUndrain = useCallback(
    (cellId: string) => {
      setSelected({ kind: "cell", id: cellId });
      const cell = statusData?.cells.find((item) => item.cell_id === cellId);
      if (cell && !cell.draining) {
        toast.info(t("toast.undrainAlready", { cell: cellId }));
        return;
      }
      void undrainMutation.mutateAsync(cellId).catch(() => undefined);
    },
    [statusData, t, undrainMutation],
  );

  const quickRevokeLease = useCallback(
    (leaseId: string) => {
      void revokeMutation
        .mutateAsync({ leaseId, reason: "noc_console_inline" })
        .catch(() => undefined);
    },
    [revokeMutation],
  );

  const quickRevokeEndpoint = useCallback(
    (endpointId: string) => {
      void revokeMutation
        .mutateAsync({ endpointId, reason: "noc_console_inline" })
        .catch(() => undefined);
    },
    [revokeMutation],
  );

  const status = statusData ?? null;
  const fetchError = statusQuery.error ?? metricsQuery.error ?? healthQuery.error;
  const devicesError = devicesQuery.error
    ? errorText(devicesQuery.error, locale)
    : null;
  const invitesError = invitesQuery.error
    ? errorText(invitesQuery.error, locale)
    : null;
  const inviteEndpoints = useMemo(
    () => knownEndpoints(status?.routes ?? [], status?.cells ?? [], devices),
    [status, devices],
  );
  const selectedDevice =
    selected?.kind === "device"
      ? devices.find((device) => device.device_id === selected.id)
      : undefined;

  const cells = useMemo(
    () =>
      (status?.cells ?? []).filter((cell) =>
        matchesFilter(
          `${cell.cell_id} ${cell.advertise_url} ${cell.internal_url} ${cell.endpoints.join(" ")} ${cell.healthy ? "healthy 健康" : "unhealthy 异常"} ${cell.draining ? "draining Drain 排空" : ""} epoch Epoch ${cell.epoch} endpoint Endpoint`,
          filters.cells,
        ),
      ),
    [status, filters.cells],
  );
  const routes = useMemo(
    () =>
      (status?.routes ?? []).filter((route) =>
        matchesFilter(
          `${route.endpoint_id} ${route.cell_id} epoch Epoch ${route.epoch} route Route 路由`,
          filters.routes,
        ),
      ),
    [status, filters.routes],
  );
  const leases = useMemo(
    () =>
      (status?.leases ?? []).filter((lease) =>
        matchesFilter(
          `${lease.lease_id} ${lease.endpoint_id} ${lease.subject} ${lease.cell_id} epoch Epoch ${lease.epoch} lease Lease 租约 endpoint Endpoint`,
          filters.leases,
        ),
      ),
    [status, filters.leases],
  );

  const paletteEntries = useMemo<PaletteEntry[]>(() => {
    const entries: PaletteEntry[] = [
      {
        id: "cmd-refresh",
        kind: "action",
        label: t("palette.refreshLabel"),
        meta: t("palette.refreshMeta"),
        keywords: t("palette.refreshKeywords"),
        action: refreshNow,
      },
      {
        id: "cmd-pause",
        kind: "action",
        label: t("palette.pauseLabel"),
        meta:
          pollSeconds === 0
            ? t("palette.pauseResumeMeta")
            : t("palette.pausePauseMeta", { seconds: pollSeconds }),
        keywords: t("palette.pauseKeywords"),
        action: togglePause,
      },
      {
        id: "cmd-open-devices",
        kind: "action",
        label: t("palette.openDevicesLabel"),
        meta: t("palette.openDevicesMeta"),
        keywords: t("palette.openDevicesKeywords"),
        action: () =>
          setDockLayout((current) => selectDockTab(current, "devices")),
      },
      {
        id: "cmd-pair-invite",
        kind: "action",
        label: t("palette.pairInviteLabel"),
        meta: t("palette.pairInviteMeta"),
        keywords: t("palette.pairInviteKeywords"),
        action: () => setInviteOpen(true),
      },
      {
        id: "cmd-environments",
        kind: "action",
        label: t("palette.environmentLabel"),
        meta: describeBaseUrl(baseUrl, t("common.sameOrigin")),
        keywords: t("palette.environmentKeywords"),
        action: () => setConnectionOpen(true),
      },
      {
        id: "cmd-language",
        kind: "action",
        label: t("palette.languageLabel"),
        meta:
          locale === "zh-CN"
            ? t("palette.languageMetaChinese")
            : t("palette.languageMetaEnglish"),
        keywords: t("palette.languageKeywords"),
        action: toggleLocale,
      },
    ];
    for (const device of devices) {
      const revoked = isDeviceRevoked(device);
      entries.push({
        id: `device-${device.device_id}`,
        kind: "device",
        label: t("palette.deviceLabel", { id: device.device_id }),
        meta: t("palette.deviceMeta", {
          role:
            device.role === "host"
              ? t("pairing.roleHost")
              : t("pairing.roleClient"),
          endpoint: device.endpoint_id,
          status: revoked
            ? t("pairing.statusRevoked")
            : t("pairing.statusActive"),
          ver: device.current_ver,
        }),
        keywords: t("palette.deviceKeywords", {
          id: device.device_id,
          endpoint: device.endpoint_id,
          label: device.label ?? "",
        }),
        action: () => {
          setDockLayout((current) => selectDockTab(current, "devices"));
          setSelected({ kind: "device", id: device.device_id });
        },
      });
      if (!revoked) {
        entries.push({
          id: `revoke-device-${device.device_id}`,
          kind: "action",
          label: t("palette.revokeDeviceLabel", { id: device.device_id }),
          meta: t("palette.revokeDeviceMeta", { id: device.device_id }),
          keywords: t("palette.revokeDeviceKeywords", { id: device.device_id }),
          action: () => setRevokeTarget(device),
        });
      }
    }
    if (!status) {
      return entries;
    }
    for (const cell of status.cells) {
      const cellStatusText = !cell.healthy
        ? t("common.unhealthy")
        : cell.draining
          ? t("common.draining")
          : t("common.healthy");
      entries.push({
        id: `cell-${cell.cell_id}`,
        kind: "cell",
        label: t("palette.cellLabel", { id: cell.cell_id }),
        meta: t("palette.cellMeta", {
          status: cellStatusText,
          splices: cell.active_splices,
          capacity: cell.capacity,
          epoch: cell.epoch,
        }),
        keywords: t("palette.cellKeywords", {
          id: cell.cell_id,
          endpoints: cell.endpoints.join(" "),
        }),
        action: () => setSelected({ kind: "cell", id: cell.cell_id }),
      });
      if (!cell.draining) {
        entries.push({
          id: `drain-${cell.cell_id}`,
          kind: "action",
          label: t("palette.drainLabel", { id: cell.cell_id }),
          meta: t("palette.drainMeta", { id: cell.cell_id }),
          keywords: t("palette.drainKeywords", { id: cell.cell_id }),
          action: () => quickDrain(cell.cell_id),
        });
      }
    }
    for (const route of status.routes) {
      entries.push({
        id: `endpoint-${route.endpoint_id}`,
        kind: "endpoint",
        label: t("palette.endpointLabel", { id: route.endpoint_id }),
        meta: t("palette.endpointMeta", {
          cell: route.cell_id,
          epoch: route.epoch,
        }),
        keywords: t("palette.endpointKeywords", { id: route.endpoint_id }),
        action: () => setSelected({ kind: "endpoint", id: route.endpoint_id }),
      });
      entries.push({
        id: `revoke-endpoint-${route.endpoint_id}`,
        kind: "action",
        label: t("palette.revokeEndpointLabel", { id: route.endpoint_id }),
        meta: t("palette.revokeEndpointMeta", { id: route.endpoint_id }),
        keywords: t("palette.revokeEndpointKeywords", { id: route.endpoint_id }),
        action: () => quickRevokeEndpoint(route.endpoint_id),
      });
    }
    for (const lease of status.leases ?? []) {
      entries.push({
        id: `lease-${lease.lease_id}`,
        kind: "lease",
        label: t("palette.leaseLabel", { id: lease.lease_id }),
        meta: t("palette.leaseMeta", {
          endpoint: lease.endpoint_id,
          cell: lease.cell_id,
          subject: lease.subject,
        }),
        keywords: t("palette.leaseKeywords", {
          id: lease.lease_id,
          endpoint: lease.endpoint_id,
          subject: lease.subject,
        }),
        action: () => setSelected({ kind: "lease", id: lease.lease_id }),
      });
      entries.push({
        id: `revoke-lease-${lease.lease_id}`,
        kind: "action",
        label: t("palette.revokeLeaseLabel", { id: lease.lease_id }),
        meta: t("palette.revokeLeaseMeta", { id: lease.lease_id }),
        keywords: t("palette.revokeLeaseKeywords", {
          id: lease.lease_id,
          endpoint: lease.endpoint_id,
        }),
        action: () => quickRevokeLease(lease.lease_id),
      });
    }
    return entries;
  }, [
    status,
    pollSeconds,
    refreshNow,
    togglePause,
    quickDrain,
    quickRevokeEndpoint,
    quickRevokeLease,
    devices,
    baseUrl,
    locale,
    t,
    toggleLocale,
  ]);

  useEffect(() => {
    if (!auth) {
      return;
    }
    const handleKeyDown = (event: KeyboardEvent) => {
      if (inviteOpen || revokeTarget) {
        return;
      }
      const target = event.target as HTMLElement | null;
      const typing =
        target !== null &&
        (target.tagName === "INPUT" ||
          target.tagName === "TEXTAREA" ||
          target.tagName === "SELECT" ||
          target.isContentEditable);
      if ((event.metaKey || event.ctrlKey) && event.key.toLowerCase() === "k") {
        event.preventDefault();
        setPaletteOpen((open) => !open);
        return;
      }
      if ((event.metaKey || event.ctrlKey) && event.key.toLowerCase() === "j") {
        event.preventDefault();
        setDockLayout((current) => ({
          ...current,
          mode: toggleDockMode(current.mode),
        }));
        return;
      }
      if (event.key === "Escape") {
        if (paletteOpen) {
          setPaletteOpen(false);
          return;
        }
        if (typing) {
          target.blur();
          return;
        }
        if (selected) {
          setSelected(null);
        }
        return;
      }
      if (paletteOpen || typing || event.metaKey || event.ctrlKey || event.altKey) {
        return;
      }
      if (event.key === "/") {
        event.preventDefault();
        // A tab without a filter gives way to the last table shown, and a closed dock opens.
        const tab =
          dockLayout.tab === "events" ||
          dockLayout.tab === "devices" ||
          isTablePanel(dockLayout.tab)
            ? dockLayout.tab
            : activePanel;
        setDockLayout((current) => selectDockTab(current, tab));
        const filterId =
          tab === "events"
            ? "event-filter"
            : tab === "devices"
              ? "filter-devices"
              : `filter-${tab}`;
        // The filter of a tab that was not on show exists only once that tab has rendered.
        requestAnimationFrame(() => document.getElementById(filterId)?.focus());
        return;
      }
      if (event.key === "j" || event.key === "k") {
        event.preventDefault();
        const items: Selection[] =
          dockLayout.tab === "devices"
            ? devices.map((device) => ({ kind: "device", id: device.device_id }))
            : activePanel === "cells"
              ? cells.map((cell) => ({ kind: "cell", id: cell.cell_id }))
              : activePanel === "routes"
                ? routes.map((route) => ({
                    kind: "endpoint",
                    id: route.endpoint_id,
                  }))
                : leases.map((lease) => ({
                    kind: "lease",
                    id: lease.lease_id,
                  }));
        if (items.length === 0) {
          return;
        }
        const currentIndex = items.findIndex(
          (item) => selected?.kind === item.kind && selected.id === item.id,
        );
        const direction = event.key === "j" ? 1 : -1;
        const nextIndex =
          currentIndex === -1
            ? direction > 0
              ? 0
              : items.length - 1
            : (currentIndex + direction + items.length) % items.length;
        const next = items[nextIndex];
        if (next) {
          setSelected(next);
        }
        return;
      }
      if (event.key === "d") {
        event.preventDefault();
        const cellId = selected?.kind === "cell" ? selected.id : cells[0]?.cell_id;
        if (cellId) {
          quickDrain(cellId);
        }
        return;
      }
      if (event.key === "r") {
        event.preventDefault();
        if (selected?.kind === "device") {
          const device = devices.find((item) => item.device_id === selected.id);
          if (device && !isDeviceRevoked(device)) {
            setRevokeTarget(device);
          }
          return;
        }
        if (activePanel === "leases" || selected?.kind === "lease") {
          const leaseId = selected?.kind === "lease" ? selected.id : leases[0]?.lease_id;
          if (leaseId) {
            quickRevokeLease(leaseId);
          }
        } else if (activePanel === "routes" || selected?.kind === "endpoint") {
          const endpointId =
            selected?.kind === "endpoint" ? selected.id : routes[0]?.endpoint_id;
          if (endpointId) {
            quickRevokeEndpoint(endpointId);
          }
        }
      }
    };
    window.addEventListener("keydown", handleKeyDown);
    return () => window.removeEventListener("keydown", handleKeyDown);
  }, [
    auth,
    paletteOpen,
    selected,
    activePanel,
    dockLayout.tab,
    cells,
    routes,
    leases,
    devices,
    inviteOpen,
    revokeTarget,
    quickDrain,
    quickRevokeLease,
    quickRevokeEndpoint,
  ]);

  async function handleLogin(event: FormEvent): Promise<void> {
    event.preventDefault();
    const value = authInput.trim();
    if (!value) {
      setAuthError(t("login.errorEmpty"));
      return;
    }
    let normalized: string;
    try {
      normalized = normalizeBaseUrl(baseUrl, {
        protocol: t("env.errorProtocol"),
        invalid: t("env.errorInvalid"),
      });
    } catch (error) {
      setAuthError(error instanceof Error ? error.message : String(error));
      return;
    }
    setAuthenticating(true);
    setAuthError(null);
    const credential: AuthCredential = { kind: authKind, value };
    const candidate = new DirectorClient(normalized, credential, (call) => {
      setApiCalls((current) => [call, ...current].slice(0, API_LOG_LIMIT));
    });
    try {
      await candidate.status();
      const upserted = upsertEnvironment(environments, normalized, undefined, t("env.localDirectorSameOrigin"));
      setEnvironments(upserted.environments);
      saveEnvironments(upserted.environments);
      saveSelectedBaseUrl(normalized);
      queryClient.removeQueries({ queryKey: ["director"] });
      resetConsoleState();
      setBaseUrl(normalized);
      setAuth(credential);
      saveSession({ baseUrl: normalized, kind: authKind, value });
      setAuthInput("");
      toast.success(
        t("login.toastConnected", {
          base: describeBaseUrl(normalized, t("common.sameOrigin")),
        }),
      );
    } catch (error) {
      setAuthError(errorText(error, locale));
    } finally {
      setAuthenticating(false);
    }
  }

  function handleLogout(): void {
    clearSession();
    queryClient.removeQueries({ queryKey: ["director"] });
    setAuth(null);
    resetConsoleState();
  }

  function handleSelectBaseUrl(nextBaseUrl: string): void {
    if (nextBaseUrl !== baseUrl) {
      setBaseUrl(nextBaseUrl);
      setAuthError(null);
      saveSelectedBaseUrl(nextBaseUrl);
    }
  }

  function handleConnectEnvironment(nextBaseUrl: string): void {
    if (nextBaseUrl === baseUrl && auth) {
      setConnectionOpen(false);
      return;
    }
    clearSession();
    queryClient.removeQueries({ queryKey: ["director"] });
    setBaseUrl(nextBaseUrl);
    saveSelectedBaseUrl(nextBaseUrl);
    setAuth(null);
    resetConsoleState();
    toast.info(
      t("topbar.switchedTo", {
        base: describeBaseUrl(nextBaseUrl, t("common.sameOrigin")),
      }),
    );
  }

  function handleSaveEnvironment(name: string, nextBaseUrl: string): void {
    const upserted = upsertEnvironment(
      environments,
      nextBaseUrl,
      name,
      t("env.localDirectorSameOrigin"),
    );
    setEnvironments(upserted.environments);
    saveEnvironments(upserted.environments);
    toast.success(
      t("topbar.savedEnvironment", {
        name: localizedEnvironmentName(upserted.saved.name, locale),
      }),
    );
  }

  function handleDeleteEnvironment(id: string): void {
    const next = environments.filter((entry) => entry.id !== id);
    setEnvironments(next);
    saveEnvironments(next);
  }

  if (!auth) {
    return (
      <div className="login-shell">
        {desktop && <div className="desktop-drag-strip" />}
        <div className="login-grid" />
        <div className="login-card">
          <div className="login-brand">
            <div className="brand-mark large">
              <svg viewBox="0 0 40 40" aria-hidden="true">
                <polygon points="20,2 36,11 36,29 20,38 4,29 4,11" fill="none" stroke="#38bdf8" strokeWidth="1.6" />
                <polygon points="20,9 30,15 30,25 20,31 10,25 10,15" fill="none" stroke="#34d399" strokeWidth="1.2" opacity="0.7" />
                <circle cx="20" cy="20" r="3" fill="#34d399" />
              </svg>
            </div>
            <div className="login-brand-copy">
              <div className="brand-kicker">{t("login.kicker")}</div>
              <h1 className="login-title">{t("login.title")}</h1>
            </div>
            <LanguageToggle className="login-lang" />
          </div>
          <p className="login-copy">{t("login.copy")}</p>
          <form onSubmit={(event) => void handleLogin(event)} className="login-form">
            <div>
              <label className="field-label flex items-center gap-1.5" htmlFor="director-base-url">
                <Server className="h-3 w-3 text-[#38bdf8]" /> {t("login.baseUrlLabel")}
              </label>
              <input
                id="director-base-url"
                className="text-input"
                type="text"
                autoComplete="off"
                spellCheck={false}
                placeholder={t("login.baseUrlPlaceholder")}
                value={baseUrl}
                onChange={(event) => setBaseUrl(event.target.value)}
                disabled={authenticating}
              />
              {environments.length > 0 && (
                <div className="mt-2 flex flex-wrap gap-1.5">
                  {environments.map((environment) => (
                    <button
                      key={environment.id}
                      type="button"
                      onClick={() => handleSelectBaseUrl(environment.baseUrl)}
                      className={`rounded-md border px-2 py-1 font-mono text-[12px] tracking-[0.06em] transition-colors ${
                        environment.baseUrl === baseUrl
                          ? "border-[#2c5d82] bg-[#10243a] text-[#7dd3fc]"
                          : "border-[#1e3148] bg-[#0a1320] text-[#7d8da6] hover:border-[#2a4664] hover:text-[#bfe0ff]"
                      }`}
                    >
                      {localizedEnvironmentName(environment.name, locale)}
                    </button>
                  ))}
                </div>
              )}
            </div>
            <div className="auth-tabs">
              <button
                type="button"
                className={`auth-tab ${authKind === "secret" ? "active" : ""}`}
                onClick={() => setAuthKind("secret")}
              >
                {t("login.secretTab")}
              </button>
              <button
                type="button"
                className={`auth-tab ${authKind === "jwt" ? "active" : ""}`}
                onClick={() => setAuthKind("jwt")}
              >
                {t("login.jwtTab")}
              </button>
            </div>
            <label className="field-label" htmlFor="auth-input">
              {authKind === "secret" ? "x-fast-relay-admin-secret" : "Authorization: Bearer <jwt>"}
            </label>
            <input
              id="auth-input"
              className="text-input large"
              type="password"
              autoComplete="off"
              spellCheck={false}
              placeholder={authKind === "secret" ? t("login.secretPlaceholder") : "eyJhbGciOiJFUzI1NiJ9…"}
              value={authInput}
              onChange={(event) => setAuthInput(event.target.value)}
              disabled={authenticating}
            />
            {authError && <div className="login-error">{authError}</div>}
            <button className="button cyan-solid login-submit" disabled={authenticating}>
              {authenticating ? t("login.verifying") : t("login.submit")}
            </button>
          </form>
          <div className="login-footer">
            <span className="inline-flex items-center gap-1.5">
              <i className="status-dot healthy" /> {t("login.footerCapability")}
            </span>
            <span className="inline-flex items-center gap-1.5">
              {desktop ? (
                <>
                  <Layers className="h-3 w-3" />{" "}
                  {t("login.footerDesktop", {
                    version: desktop.appVersion,
                    platform: desktop.platform,
                  })}
                </>
              ) : (
                <>
                  <ShieldCheck className="h-3 w-3" /> {t("login.footerOps")}
                </>
              )}
            </span>
          </div>
          <ConnectionDialog
            open={connectionOpen}
            onOpenChange={setConnectionOpen}
            currentBaseUrl={baseUrl}
            environments={environments}
            onConnect={handleConnectEnvironment}
            onSaveEnvironment={handleSaveEnvironment}
            onDeleteEnvironment={handleDeleteEnvironment}
          />
        </div>
      </div>
    );
  }

  const sample = history.length > 0 ? history[history.length - 1] : undefined;
  const healthyCells = status ? status.cells.filter((cell) => cell.healthy).length : 0;
  const totalCells = status ? status.cells.length : 0;
  const totalCapacity = status ? status.cells.reduce((sum, cell) => sum + cell.capacity, 0) : 0;
  const activeSplices = sample?.splices ?? 0;
  const throughput = sample?.throughputBps ?? 0;
  const nowUnixMs = status?.server_time_unix_ms ?? Date.now();
  // A table shows how many rows pass its filter only while a filter is narrowing it.
  const tableCount = (shown: number, total: number): string =>
    shown === total ? formatCount(total) : `${formatCount(shown)}/${formatCount(total)}`;
  const dockTabs: DockTabSpec[] = [
    {
      id: "cells",
      label: t("dock.tabCells"),
      icon: <Boxes className="h-3 w-3" />,
      count: tableCount(cells.length, status?.cells.length ?? 0),
    },
    {
      id: "routes",
      label: t("dock.tabRoutes"),
      icon: <Route className="h-3 w-3" />,
      count: tableCount(routes.length, status?.routes.length ?? 0),
    },
    {
      id: "leases",
      label: t("dock.tabLeases"),
      icon: <KeyRound className="h-3 w-3" />,
      count: tableCount(leases.length, status?.leases?.length ?? 0),
    },
    {
      id: "devices",
      label: t("dock.tabDevices"),
      icon: <ShieldCheck className="h-3 w-3" />,
      count: formatCount(devices.length),
    },
    {
      id: "events",
      label: t("dock.tabEvents"),
      icon: <Activity className="h-3 w-3" />,
      count: formatCount(events.length),
    },
    {
      id: "metrics",
      label: t("dock.tabMetrics"),
      icon: <LineChart className="h-3 w-3" />,
      count: formatCount(history.length),
    },
    {
      id: "api",
      label: t("dock.tabApi"),
      icon: <TerminalSquare className="h-3 w-3" />,
      count: formatCount(apiCalls.length),
    },
  ];
  const dockPanel = dockLayout.mode === "collapsed" ? null : dockLayout.tab;
  const lowerTab: LowerTab | null =
    dockPanel === "events" || dockPanel === "metrics" || dockPanel === "api"
      ? dockPanel
      : null;

  return (
    <div className="app-shell">
      <header className="topbar">
        <div className="brand">
          <div className="brand-mark">
            <svg viewBox="0 0 40 40" aria-hidden="true">
              <polygon points="20,2 36,11 36,29 20,38 4,29 4,11" fill="none" stroke="#38bdf8" strokeWidth="1.7" />
              <polygon points="20,9 30,15 30,25 20,31 10,25 10,15" fill="none" stroke="#34d399" strokeWidth="1.2" opacity="0.7" />
              <circle cx="20" cy="20" r="3" fill="#34d399" className="status-core-pulse" />
            </svg>
          </div>
          <div className="brand-copy">
            <div className="brand-kicker">{t("login.kicker")}</div>
            <div className="brand-title">{t("login.title")}</div>
          </div>
        </div>
        <div className="topbar-center">
          <span className="link-pill">
            <i className={`status-dot ${fetchError ? "unhealthy" : "healthy"}`} />
            {t("topbar.directorLink")}
          </span>
          <Tooltip>
            <TooltipTrigger asChild>
              <button
                className="connection-pill"
                onClick={() => setConnectionOpen(true)}
                aria-label={t("topbar.connectionAria")}
              >
                <Server className="h-3 w-3 shrink-0 text-[#38bdf8]" />
                <span className="max-w-[190px] truncate">
                  {describeBaseUrl(baseUrl, t("common.sameOrigin"))}
                </span>
                <ChevronDown className="h-3 w-3 shrink-0 text-[#5f7692]" />
              </button>
            </TooltipTrigger>
            <TooltipContent side="bottom">
              {t("topbar.connectionTooltip")}
            </TooltipContent>
          </Tooltip>
          <span className="mono-meta">
            {health?.role ?? status?.role ?? "director"} · v{health?.version ?? status?.version ?? "—"}
          </span>
        </div>
        <div className="topbar-actions">
          <button
            className="pair-trigger"
            onClick={() => setInviteOpen(true)}
            aria-label={t("topbar.pairDeviceAria")}
          >
            <KeyRound className="h-3 w-3" />
            <span>{t("topbar.pairDevice")}</span>
          </button>
          <button
            className="palette-trigger"
            onClick={() => setPaletteOpen(true)}
            aria-label={t("topbar.openPaletteAria")}
          >
            <Command className="h-3 w-3" />
            <kbd>⌘K</kbd>
            <span>{t("topbar.commands")}</span>
          </button>
          <div className="cadence-group" role="group" aria-label={t("topbar.pollingCadenceAria")}>
            {[2, 5].map((seconds) => (
              <button
                key={seconds}
                className={`cadence-button ${pollSeconds === seconds ? "active" : ""}`}
                onClick={() => setPollSeconds(seconds)}
              >
                {t("topbar.cadenceSeconds", { seconds })}
              </button>
            ))}
            <button
              className={`cadence-button ${pollSeconds === 0 ? "active" : ""}`}
              onClick={() => setPollSeconds(0)}
            >
              {t("topbar.pause")}
            </button>
          </div>
          <Tooltip>
            <TooltipTrigger asChild>
              <button
                className="refresh-button"
                onClick={refreshNow}
                aria-label={t("topbar.refreshAria")}
              >
                <RefreshCw className="h-3.5 w-3.5" />
              </button>
            </TooltipTrigger>
            <TooltipContent side="bottom">{t("topbar.refreshTooltip")}</TooltipContent>
          </Tooltip>
          <LanguageToggle />
          <div className="operator-pill">
            <span className="operator-kind">
              {auth.kind === "secret" ? t("topbar.adminSecret") : t("topbar.adminJwt")}
            </span>
            <span className="operator-role">
              <i className="status-dot healthy" /> {t("topbar.operator")}
            </span>
          </div>
          <button className="logout-button" onClick={handleLogout}>
            <LogOut className="h-3 w-3" />
            {t("topbar.exit")}
          </button>
        </div>
      </header>

      <div className="workspace">
        <main className="main-column">
          {fetchError && (
            <div className="error-banner">
              <span className="error-tag">{t("topbar.telemetryDegraded")}</span>
              <span>{errorText(fetchError, locale)}</span>
            </div>
          )}

          <section className="kpi-grid" aria-label={t("kpi.aria")}>
            <div className="kpi-card accent-emerald">
              <div className="kpi-top">
                <span className="micro-label">{t("kpi.activeSplices")}</span>
                <ArrowDownUp className="kpi-glyph h-3.5 w-3.5" />
              </div>
              <div className="kpi-value">{formatCount(activeSplices)}</div>
              <div className="kpi-sub">
                <i className="status-dot healthy" /> {t("kpi.relayingCiphertext")}
              </div>
            </div>
            <div className="kpi-card accent-cyan">
              <div className="kpi-top">
                <span className="micro-label">{t("kpi.relayThroughput")}</span>
                <Gauge className="kpi-glyph h-3.5 w-3.5" />
              </div>
              <div className="kpi-value">{formatBytesRate(throughput)}</div>
              <div className="kpi-sub">
                {t("kpi.totalRelayed", { total: formatCompact(sample?.bytesTotal ?? 0) })}
              </div>
            </div>
            <div className="kpi-card accent-indigo">
              <div className="kpi-top">
                <span className="micro-label">{t("kpi.activeLeases")}</span>
                <KeyRound className="kpi-glyph h-3.5 w-3.5" />
              </div>
              <div className="kpi-value">{formatCount(status?.active_leases ?? 0)}</div>
              <div className="kpi-sub">{t("kpi.shortTtlGrants")}</div>
            </div>
            <div className="kpi-card accent-emerald">
              <div className="kpi-top">
                <span className="micro-label">{t("kpi.cellsOnline")}</span>
                <Boxes className="kpi-glyph h-3.5 w-3.5" />
              </div>
              <div className="kpi-value">
                {healthyCells}
                <span className="kpi-denom">/{totalCells}</span>
              </div>
              <div className="kpi-sub">
                {t("kpi.capacitySplices", { capacity: formatCount(totalCapacity) })}
              </div>
            </div>
            <div className="kpi-card accent-sky">
              <div className="kpi-top">
                <span className="micro-label">{t("kpi.routesControls")}</span>
                <Network className="kpi-glyph h-3.5 w-3.5" />
              </div>
              <div className="kpi-value">{formatCount(status?.routes.length ?? 0)}</div>
              <div className="kpi-sub">
                {t("kpi.hostControlLinks", { controls: formatCount(sample?.controls ?? 0) })}
              </div>
            </div>
            <div className="kpi-card accent-rose">
              <div className="kpi-top">
                <span className="micro-label">{t("kpi.revocations")}</span>
                <Ban className="kpi-glyph h-3.5 w-3.5" />
              </div>
              <div className="kpi-value">{formatCount(status?.revocations_total ?? 0)}</div>
              <div className="kpi-sub">
                {t("kpi.kickedSplices", { kicked: formatCount(sample?.kickedTotal ?? 0) })}
              </div>
            </div>
          </section>

          <div className="stage-split" style={STAGE_SPLIT_LIMITS}>
            <section
              className="panel topology-panel"
              hidden={dockLayout.mode === "maximized"}
            >
              <div className="panel-header compact">
                <div>
                  <div className="micro-label accent-cyan">{t("topology.realTimeFabric")}</div>
                  <h2 className="panel-title">{t("topology.title")}</h2>
                </div>
                <div className="panel-header-stats">
                  <span className="stat-chip">
                    {t("topology.statCells", { healthy: healthyCells, total: totalCells })}
                  </span>
                  <span className="stat-chip">
                    {t("topology.statRoutes", {
                      count: formatCount(status?.routes.length ?? 0),
                    })}
                  </span>
                  <span className="stat-chip">
                    {t("topology.statSplices", { count: formatCount(activeSplices) })}
                  </span>
                  <span className="stat-chip">
                    {t("topology.statLeases", {
                      count: formatCount(status?.active_leases ?? 0),
                    })}
                  </span>
                  <span className="sync-meta">
                    <i className={`status-dot ${pollSeconds === 0 ? "paused" : "healthy"}`} />
                    {pollSeconds === 0
                      ? t("topology.streamPaused")
                      : t("topology.live", { seconds: pollSeconds })}
                    {lastSync ? ` · ${formatClock(lastSync)}` : ""}
                  </span>
                </div>
              </div>
              {status ? (
                <Topology
                  status={status}
                  selected={selected}
                  onSelect={setSelected}
                  nowUnixMs={nowUnixMs}
                  cellMetrics={cellMetrics}
                />
              ) : (
                <div className="topology-empty">{t("topology.loading")}</div>
              )}
            </section>

            <BottomDock tabs={dockTabs} layout={dockLayout} onLayoutChange={setDockLayout}>
              {dockPanel !== null && isTablePanel(dockPanel) && (
                <DetailTables
                  panel={dockPanel}
                  cells={cells}
                  routes={routes}
                  leases={leases}
                  allCells={status?.cells ?? []}
                  allRoutes={status?.routes ?? []}
                  nowUnixMs={nowUnixMs}
                  selected={selected}
                  cellMetrics={cellMetrics}
                  filters={filters}
                  onFilterChange={(panel, value) =>
                    setFilters((current) => ({ ...current, [panel]: value }))
                  }
                  onSelect={setSelected}
                  onDrain={quickDrain}
                  onUndrain={quickUndrain}
                  onRevokeLease={quickRevokeLease}
                  onRevokeEndpoint={quickRevokeEndpoint}
                />
              )}
              {dockPanel === "devices" && (
                <DevicesPanel
                  devices={devices}
                  invites={pairInvites}
                  devicesLoading={devicesQuery.isPending}
                  invitesLoading={invitesQuery.isPending}
                  devicesError={devicesError}
                  invitesError={invitesError}
                  selected={selected}
                  onSelectDevice={(id) => setSelected({ kind: "device", id })}
                  onRequestRevoke={(device) => setRevokeTarget(device)}
                  onGenerateInvite={() => setInviteOpen(true)}
                  onRefresh={refreshNow}
                  onRetryDevices={() => void devicesQuery.refetch()}
                  onRetryInvites={() => void invitesQuery.refetch()}
                  onCopy={(label) => toast.success(t("toast.copied", { label }))}
                />
              )}
              <Workbench
                tab={lowerTab}
                events={events}
                onClearEvents={() => setEvents([])}
                history={history}
                sample={sample}
                metricRows={metricRows}
                rawMetrics={rawMetrics}
                lastSync={lastSync}
                pollSeconds={pollSeconds}
                apiCalls={apiCalls}
                onClearApiCalls={() => setApiCalls([])}
              />
            </BottomDock>
          </div>
        </main>

        {selected && status && (
          <InspectorDock
            width={dockLayout.inspectorWidth}
            onWidthChange={(inspectorWidth) =>
              setDockLayout((current) => ({ ...current, inspectorWidth }))
            }
          >
            <Inspector
              status={status}
              selection={selected}
              device={selectedDevice}
              cellMetrics={cellMetrics}
              onClose={() => setSelected(null)}
              onDrain={handleDrain}
              onUndrain={handleUndrain}
              onRevoke={handleRevoke}
              onRequestRevokeDevice={(device) => setRevokeTarget(device)}
            />
          </InspectorDock>
        )}
      </div>

      <footer className="shortcut-bar">
        <span className="shortcut-status">
          <i className={`status-dot ${pollSeconds === 0 ? "paused" : "healthy"}`} />
          {pollSeconds === 0
            ? t("topology.streamPaused")
            : t("topology.live", { seconds: pollSeconds })}
          {lastSync ? ` · ${formatClock(lastSync)}` : ""} ·{" "}
          {t("shortcut.counts", { events: events.length, apiCalls: apiCalls.length })}
        </span>
        <span className="shortcut-hints">
          <span><kbd>⌘K</kbd> {t("shortcut.palette")}</span>
          <span><kbd>j</kbd><kbd>k</kbd> {t("shortcut.select")}</span>
          <span><kbd>d</kbd> {t("shortcut.drain")}</span>
          <span><kbd>r</kbd> {t("shortcut.revoke")}</span>
          <span><kbd>/</kbd> {t("shortcut.filter")}</span>
          <span><kbd>⌘J</kbd> {t("shortcut.dock")}</span>
          <span><kbd>esc</kbd> {t("shortcut.close")}</span>
        </span>
      </footer>

      {paletteOpen && (
        <CommandPalette
          open={paletteOpen}
          entries={paletteEntries}
          onClose={() => setPaletteOpen(false)}
        />
      )}

      <ConnectionDialog
        open={connectionOpen}
        onOpenChange={setConnectionOpen}
        currentBaseUrl={baseUrl}
        environments={environments}
        onConnect={handleConnectEnvironment}
        onSaveEnvironment={handleSaveEnvironment}
        onDeleteEnvironment={handleDeleteEnvironment}
      />

      <PairInviteDialog
        open={inviteOpen}
        onOpenChange={setInviteOpen}
        directorUrl={baseUrl}
        endpoints={inviteEndpoints}
        onCreate={handleCreateInvite}
        onCopy={(label) => toast.success(t("toast.copied", { label }))}
      />

      <RevokeDeviceDialog
        device={revokeTarget}
        open={revokeTarget !== null}
        onOpenChange={(open) => {
          if (!open) {
            setRevokeTarget(null);
          }
        }}
        onConfirm={handleRevokeDevice}
      />
    </div>
  );
}
