import { useCallback, useEffect, useMemo, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { getCurrentWindow } from "@tauri-apps/api/window";
import Clients from "./components/Clients";
import ConfirmModal from "./components/ConfirmModal";
import DashboardView from "./components/DashboardView";
import { useShallow } from "zustand/react/shallow";
import { useAppVisibility } from "./lib/useAppVisibility";
import { useSerialPoll } from "./lib/useSerialPoll";
import EventsLog from "./components/EventsLog";
import Inbounds from "./components/Inbounds";
import LogsView from "./components/LogsView";
import Onboarding from "./components/Onboarding";
import QrModal from "./components/QrModal";
import RoutingEditor from "./components/RoutingEditor";
import Settings from "./components/Settings";
import Sidebar, { type AppView } from "./components/Sidebar";
import SslCertificates from "./components/SslCertificates";
import TerminalView from "./components/TerminalView";
import ToastHost from "./components/ToastHost";
import Topbar from "./components/Topbar";
import UpdateChecker from "./components/UpdateChecker";
import { useEventsStore } from "./stores/eventsStore";
import { useMetricsStore } from "./stores/metricsStore";
import { useServerStore } from "./stores/serverStore";
import { useThreeXStore } from "./stores/threeXStore";
import type { AlertEvent, AppTheme, ServerConfig, ThreeXClient, ThreeXInbound } from "./types";

const EMPTY_INBOUNDS: ThreeXInbound[] = [];
const EMPTY_CLIENTS: ThreeXClient[] = [];
const EMPTY_EVENTS: AlertEvent[] = [];

const WINDOW_DRAG_SELECTOR = "[data-window-drag], [data-tauri-drag-region]";
const NO_WINDOW_DRAG_SELECTOR =
  "button, input, select, textarea, a, [contenteditable='true'], [data-no-window-drag]";

const shouldStartWindowDrag = (event: PointerEvent) => {
  if (event.button !== 0) return false;
  const target = event.target as HTMLElement | null;
  if (!target?.closest(WINDOW_DRAG_SELECTOR)) return false;
  return !target.closest(NO_WINDOW_DRAG_SELECTOR);
};

export default function App() {
  const [activeView, setActiveView] = useState<AppView>("dashboard");
  const [onboardingSetupServerId, setOnboardingSetupServerId] = useState<string | null>(null);
  const visible = useAppVisibility();
  const {
    servers,
    bastions,
    monitorServerId,
    monitorBastionId,
    selectedServerId,
    configPollIntervalSec,
    theme,
    loadServers,
    selectServer,
    upsertServer,
    deleteServer,
    setServerOrderLocal,
    saveServerOrder,
    upsertBastion,
    deleteBastion,
    savePollInterval,
    saveTheme,
    saveMonitorTarget,
    pingAllServers,
    isLoadingServers,
  } = useServerStore(useShallow((state) => ({
    servers: state.servers,
    bastions: state.bastions,
    monitorServerId: state.monitorServerId,
    monitorBastionId: state.monitorBastionId,
    selectedServerId: state.selectedServerId,
    configPollIntervalSec: state.configPollIntervalSec,
    theme: state.theme,
    loadServers: state.loadServers,
    selectServer: state.selectServer,
    upsertServer: state.upsertServer,
    deleteServer: state.deleteServer,
    setServerOrderLocal: state.setServerOrderLocal,
    saveServerOrder: state.saveServerOrder,
    upsertBastion: state.upsertBastion,
    deleteBastion: state.deleteBastion,
    savePollInterval: state.savePollInterval,
    saveTheme: state.saveTheme,
    saveMonitorTarget: state.saveMonitorTarget,
    pingAllServers: state.pingAllServers,
    isLoadingServers: state.isLoading,
  })));
  const {
    pollIntervalSec,
    setPollInterval,
    fetchMetrics,
    loadMetricsCache,
  } = useMetricsStore(useShallow((state) => ({
    pollIntervalSec: state.pollIntervalSec,
    setPollInterval: state.setPollInterval,
    fetchMetrics: state.fetchMetrics,
    loadMetricsCache: state.loadMetricsCache,
  })));
  const {
    isLoadingXrayConfig,
    isSavingXrayConfig,
    actionMessage,
    qrLink,
    qrTitle,
    globalStats,
    selectInbound,
    loadInbounds,
    loadClients,
    loadXrayConfig,
    saveXrayConfig,
    uploadRoutingFile,
    addClient,
    deleteClient,
    resetClientTraffic,
    resetAllExpired,
    deleteAllDisabled,
    exportClientsCsv,
    extendClient,
    generateClientLink,
    closeQr,
    restartXray,
    rebootServer,
    downloadConfig,
    refreshGlobalStats,
    selectedInboundId,
    selectedInbounds,
    selectedClients,
    selectedXrayConfig,
    panelError,
    isLoadingInbounds,
    isLoadingClients,
    isRunningAction,
  } = useThreeXStore(useShallow((state) => ({
    isLoadingXrayConfig: state.isLoadingXrayConfig,
    isSavingXrayConfig: state.isSavingXrayConfig,
    actionMessage: state.actionMessage,
    qrLink: state.qrLink,
    qrTitle: state.qrTitle,
    globalStats: state.globalStats,
    selectInbound: state.selectInbound,
    loadInbounds: state.loadInbounds,
    loadClients: state.loadClients,
    loadXrayConfig: state.loadXrayConfig,
    saveXrayConfig: state.saveXrayConfig,
    uploadRoutingFile: state.uploadRoutingFile,
    addClient: state.addClient,
    deleteClient: state.deleteClient,
    resetClientTraffic: state.resetClientTraffic,
    resetAllExpired: state.resetAllExpired,
    deleteAllDisabled: state.deleteAllDisabled,
    exportClientsCsv: state.exportClientsCsv,
    extendClient: state.extendClient,
    generateClientLink: state.generateClientLink,
    closeQr: state.closeQr,
    restartXray: state.restartXray,
    rebootServer: state.rebootServer,
    downloadConfig: state.downloadConfig,
    refreshGlobalStats: state.refreshGlobalStats,
    selectedInboundId: selectedServerId ? state.selectedInboundIdByServer[selectedServerId] ?? null : null,
    selectedInbounds: selectedServerId ? state.inboundsByServer[selectedServerId] ?? EMPTY_INBOUNDS : EMPTY_INBOUNDS,
    selectedClients: selectedServerId ? state.clientsByInbound[`${selectedServerId}:${state.selectedInboundIdByServer[selectedServerId]}`] ?? EMPTY_CLIENTS : EMPTY_CLIENTS,
    selectedXrayConfig: selectedServerId ? state.xrayConfigByServer[selectedServerId] : undefined,
    panelError: selectedServerId ? state.errorByServer[selectedServerId] : undefined,
    isLoadingInbounds: selectedServerId ? state.loadingInboundsById[selectedServerId] ?? false : false,
    isLoadingClients: selectedServerId ? state.loadingClientsById[selectedServerId] ?? false : false,
    isRunningAction: selectedServerId ? state.runningActionById[selectedServerId] ?? false : false,
  })));
  const {
    toasts,
    loadEvents,
    attachAlertListeners,
    pushToast,
    dismissToast,
    events,
    eventsError,
  } = useEventsStore(useShallow((state) => ({
    toasts: state.toasts,
    loadEvents: state.loadEvents,
    attachAlertListeners: state.attachAlertListeners,
    pushToast: state.pushToast,
    dismissToast: state.dismissToast,
    events: activeView === "events" ? state.events : EMPTY_EVENTS,
    eventsError: activeView === "events" ? state.error : null,
  })));
  const [confirm, setConfirm] = useState<{
    title: string;
    message: string;
    confirmLabel: string;
    onConfirm: () => void;
  } | null>(null);

  const selectedServer = useMemo(
    () => servers.find((server) => server.id === selectedServerId) ?? null,
    [selectedServerId, servers],
  );

  const selectedInbound = useMemo(() => selectedInbounds.find((inbound) => inbound.id === selectedInboundId) ?? null,
    [selectedInboundId, selectedInbounds]);

  useEffect(() => {
    void loadServers();
    void loadMetricsCache();
  }, [loadMetricsCache, loadServers]);

  useEffect(() => {
    setPollInterval(configPollIntervalSec);
  }, [configPollIntervalSec, setPollInterval]);

  useEffect(() => {
    const media = window.matchMedia("(prefers-color-scheme: dark)");
    const applyTheme = () => {
      const resolvedTheme = theme === "system" ? (media.matches ? "dark" : "light") : theme;
      document.documentElement.dataset.theme = resolvedTheme;
    };

    applyTheme();
    if (theme !== "system") return;

    media.addEventListener("change", applyTheme);
    return () => media.removeEventListener("change", applyTheme);
  }, [theme]);

  useEffect(() => {
    const title = selectedServer ? `${selectedServer.name} — NodeNet` : "NodeNet";
    void getCurrentWindow().setTitle(title);
  }, [selectedServer]);

  useEffect(() => {
    let cancelled = false;
    let unlisten: (() => void) | null = null;

    void loadEvents();
    void attachAlertListeners().then((fn) => {
      if (cancelled) {
        fn();
      } else {
        unlisten = fn;
      }
    });


    return () => {
      cancelled = true;
      unlisten?.();
    };
  }, [attachAlertListeners, loadEvents]);

  const pollSelectedMetrics = useCallback(async () => {
    if (selectedServerId) await fetchMetrics(selectedServerId);
  }, [fetchMetrics, selectedServerId]);
  const panelIdentity = JSON.stringify(servers.map(({ id, panelUrl }) => [id, panelUrl]).sort(([a], [b]) => String(a).localeCompare(String(b))));
  const pollGlobalStats = useCallback(async () => {
    await refreshGlobalStats(useServerStore.getState().servers);
  }, [refreshGlobalStats, panelIdentity]);
  useSerialPoll(loadEvents, Math.max(10, pollIntervalSec) * 1000, visible && activeView === "events");
  useSerialPoll(loadMetricsCache, Math.max(10, pollIntervalSec) * 1000,
    visible && servers.length > 0);
  useSerialPoll(pingAllServers, Math.max(2, pollIntervalSec) * 1000, visible && servers.length > 0);
  useSerialPoll(pollSelectedMetrics, Math.max(2, pollIntervalSec) * 1000,
    visible && activeView === "dashboard" && Boolean(selectedServerId));
  useSerialPoll(pollGlobalStats, Math.max(30, pollIntervalSec) * 1000, visible && servers.length > 0);

  useEffect(() => {
    if (!visible || !selectedServerId || !selectedServer?.panelUrl ||
      (activeView !== "inbounds" && activeView !== "clients")) return;
    void loadInbounds(selectedServerId);
  }, [activeView, loadInbounds, selectedServer?.panelUrl, selectedServerId, visible]);

  useEffect(() => {
    if (visible && activeView === "clients" && selectedServerId && selectedInboundId !== null) {
      void loadClients(selectedServerId, selectedInboundId);
    }
  }, [activeView, loadClients, selectedInboundId, selectedServerId, visible]);

  useEffect(() => {
    if (!visible || activeView !== "routing" || !selectedServerId || !selectedServer?.panelUrl) return;
    void loadXrayConfig(selectedServerId);
  }, [activeView, loadXrayConfig, selectedServer?.panelUrl, selectedServerId, visible]);

  const saveReorderedServers = useCallback(() => {
    void saveServerOrder().catch((error) => {
      pushToast("error", `Failed to save server order: ${error instanceof Error ? error.message : String(error)}`);
    });
  }, [pushToast, saveServerOrder]);

  useEffect(() => {
    const onKeyDown = (event: KeyboardEvent) => {
      if (!event.metaKey || event.altKey || event.ctrlKey || event.shiftKey) return;
      if (!/^[1-9]$/.test(event.key)) return;
      if (confirm !== null) return;

      const index = Number(event.key) - 1;
      const server = servers[index];
      if (!server) return;

      event.preventDefault();
      selectServer(server.id);
    };

    window.addEventListener("keydown", onKeyDown);
    return () => window.removeEventListener("keydown", onKeyDown);
  }, [confirm, selectServer, servers]);

  useEffect(() => {
    const unlistenPromise = listen<string>("tray-select-server", (event) => {
      selectServer(event.payload);
    });
    return () => { void unlistenPromise.then((unlisten) => unlisten()); };
  }, [selectServer]);

  useEffect(() => {
    const onPointerDown = (event: PointerEvent) => {
      if (!shouldStartWindowDrag(event)) return;
      void getCurrentWindow().startDragging();
    };

    document.addEventListener("pointerdown", onPointerDown, true);
    return () => document.removeEventListener("pointerdown", onPointerDown, true);
  }, []);

  const saveServer = async (server: ServerConfig) => {
    await upsertServer(server);
    selectServer(server.id);
  };

  const updatePollInterval = async (seconds: number) => {
    setPollInterval(seconds);
    await savePollInterval(seconds);
  };

  const updateTheme = async (nextTheme: AppTheme) => {
    await saveTheme(nextTheme);
  };

  const showOnboarding =
    (!isLoadingServers && servers.length === 0 && activeView !== "settings") ||
    onboardingSetupServerId !== null;

  if (isLoadingServers && servers.length === 0) {
    return (
      <main className="app-loading">
        <section className="app-loading-panel">
          <span className="skeleton-line short" />
          <span className="skeleton-line tall" />
          <span className="skeleton-line" />
          <span className="skeleton-line" />
        </section>
      </main>
    );
  }

  return (
    <div className="app-shell">
      <div className="window-drag-strip" data-window-drag data-tauri-drag-region />
      <Sidebar
        servers={servers}
        selectedServerId={selectedServerId}
        activeView={activeView}
        onSelectServer={selectServer}
        onReorderServers={setServerOrderLocal}
        onReorderServersEnd={saveReorderedServers}
        onChangeView={setActiveView}
      />
      <div className="main-area">
        <Topbar
          server={selectedServer}
          stats={globalStats}
          isRunningAction={isRunningAction}
          message={actionMessage}
          onRestartXray={() => {
            if (selectedServerId) void restartXray(selectedServerId);
          }}
          onReboot={() => {
            if (selectedServerId && selectedServer) {
              setConfirm({
                title: `Reboot ${selectedServer.name}?`,
                message: `Reboot ${selectedServer.name}? All connections will drop.`,
                confirmLabel: "Reboot",
                onConfirm: () => void rebootServer(selectedServerId),
              });
            }
          }}
          onBackup={() => {
            if (selectedServerId) void downloadConfig(selectedServerId);
          }}
        />
        <div className="view-slot">
          {showOnboarding ? (
            <Onboarding
              bastions={bastions}
              onCreateServer={saveServer}
              onSaveBastion={upsertBastion}
              onSetupStarted={setOnboardingSetupServerId}
              onFinishSetup={() => {
                setOnboardingSetupServerId(null);
                setActiveView("dashboard");
              }}
            />
          ) : null}
          {!showOnboarding && activeView === "dashboard" ? (
            <DashboardView server={selectedServer} />
          ) : null}
          {!showOnboarding && activeView === "inbounds" ? (
            <Inbounds
              server={selectedServer}
              inbounds={selectedInbounds}
              selectedInboundId={selectedInboundId}
              error={panelError}
              isLoading={isLoadingInbounds}
              isRunningAction={isRunningAction}
              onRefresh={() => {
                if (selectedServerId) void loadInbounds(selectedServerId);
              }}
              onSelectInbound={(inboundId) => {
                if (!selectedServerId) return;
                selectInbound(selectedServerId, inboundId);
                void loadClients(selectedServerId, inboundId);
                setActiveView("clients");
              }}
              onRestartXray={() => {
                if (selectedServerId) void restartXray(selectedServerId);
              }}
            />
          ) : null}
          {!showOnboarding && activeView === "clients" ? (
            <Clients
              server={selectedServer}
              inbound={selectedInbound}
              clients={selectedClients}
              error={panelError}
              isLoading={isLoadingClients}
              isRunningAction={isRunningAction}
              onRefresh={() => {
                if (selectedServerId && selectedInboundId !== null) {
                  void loadClients(selectedServerId, selectedInboundId);
                }
              }}
              onAddClient={(name, limitGb, expireDays) => {
                if (selectedServerId && selectedInboundId !== null) {
                  void addClient(selectedServerId, selectedInboundId, name, limitGb, expireDays);
                }
              }}
              onReset={(client: ThreeXClient) => {
                if (selectedServerId && selectedInboundId !== null) {
                  void resetClientTraffic(selectedServerId, selectedInboundId, client.id);
                }
              }}
              onDelete={(client: ThreeXClient) => {
                if (selectedServerId && selectedInboundId !== null) {
                  setConfirm({
                    title: `Delete ${client.email}?`,
                    message: `Delete ${client.email}? This cannot be undone.`,
                    confirmLabel: "Delete client",
                    onConfirm: () => void deleteClient(selectedServerId, selectedInboundId, client.id),
                  });
                }
              }}
              onExtend={(client: ThreeXClient, days) => {
                if (selectedServerId && selectedInboundId !== null) {
                  void extendClient(selectedServerId, selectedInboundId, client.id, days);
                }
              }}
              onQr={(client: ThreeXClient) => {
                if (selectedServerId && selectedInboundId !== null) {
                  void generateClientLink(selectedServerId, selectedInboundId, client);
                }
              }}
              onResetAllExpired={() => {
                if (selectedServerId && selectedInboundId !== null) {
                  void resetAllExpired(selectedServerId, selectedInboundId);
                }
              }}
              onDeleteAllDisabled={() => {
                if (selectedServerId && selectedInboundId !== null) {
                  setConfirm({
                    title: "Delete all disabled clients?",
                    message: "Delete all disabled clients? This cannot be undone.",
                    confirmLabel: "Delete disabled",
                    onConfirm: () => void deleteAllDisabled(selectedServerId, selectedInboundId),
                  });
                }
              }}
              onExportCsv={() => {
                if (selectedServerId && selectedInboundId !== null) {
                  void exportClientsCsv(selectedServerId, selectedInboundId);
                }
              }}
            />
          ) : null}
          {!showOnboarding && activeView === "routing" ? (
            <RoutingEditor
              server={selectedServer}
              config={selectedXrayConfig ?? null}
              error={panelError}
              isLoading={isLoadingXrayConfig}
              isSaving={isSavingXrayConfig}
              isUploading={isRunningAction}
              onRefresh={() => {
                if (selectedServerId) void loadXrayConfig(selectedServerId);
              }}
              onSave={async (config) => {
                if (!selectedServerId) return;
                try {
                  await saveXrayConfig(selectedServerId, config);
                  pushToast("info", "Xray routing saved and restarted");
                } catch (error) {
                  pushToast("error", error instanceof Error ? error.message : String(error));
                  throw error;
                }
              }}
              onUploadRoutingFile={async (localPath, remoteFilename) => {
                if (!selectedServerId) return "";
                try {
                  const remotePath = await uploadRoutingFile(selectedServerId, localPath, remoteFilename);
                  pushToast("info", "Routing file uploaded and Xray restarted");
                  return remotePath;
                } catch (error) {
                  pushToast("error", error instanceof Error ? error.message : String(error));
                  throw error;
                }
              }}
            />
          ) : null}
          {!showOnboarding && activeView === "terminal" ? <TerminalView server={selectedServer} /> : null}
          {!showOnboarding && activeView === "events" ? (
            <EventsLog
              events={events}
              error={eventsError}
              onRefresh={() => {
                void loadEvents();
              }}
            />
          ) : null}
          {!showOnboarding && activeView === "logs" ? (
            <LogsView
              servers={servers}
              bastions={bastions}
              monitorServerId={monitorServerId}
              monitorBastionId={monitorBastionId}
              selectedServerId={selectedServerId}
            />
          ) : null}
          {!showOnboarding && activeView === "ssl" ? <SslCertificates servers={servers} /> : null}
          {!showOnboarding && activeView === "settings" ? (
            <Settings
              servers={servers}
              bastions={bastions}
              monitorServerId={monitorServerId}
              monitorBastionId={monitorBastionId}
              pollIntervalSec={pollIntervalSec}
              theme={theme}
              onPollIntervalChange={updatePollInterval}
              onThemeChange={updateTheme}
              onMonitorTargetChange={saveMonitorTarget}
              onSaveServer={saveServer}
              onDeleteServer={deleteServer}
              onSaveBastion={upsertBastion}
              onDeleteBastion={deleteBastion}
            />
          ) : null}
        </div>
      </div>
      <QrModal title={qrTitle} link={qrLink} onClose={closeQr} />
      {confirm ? (
        <ConfirmModal
          title={confirm.title}
          message={confirm.message}
          confirmLabel={confirm.confirmLabel}
          onCancel={() => setConfirm(null)}
          onConfirm={() => {
            const action = confirm.onConfirm;
            setConfirm(null);
            action();
          }}
        />
      ) : null}
      <UpdateChecker />
      <ToastHost toasts={toasts} onDismiss={dismissToast} />
    </div>
  );
}
