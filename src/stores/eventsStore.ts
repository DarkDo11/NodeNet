import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { create } from "zustand";
import type { AlertEvent, ToastMessage } from "../types";

interface EventsState {
  events: AlertEvent[];
  toasts: ToastMessage[];
  error: string | null;
  loadEvents: () => Promise<void>;
  attachAlertListeners: () => Promise<() => void>;
  pushToast: (
    level: ToastMessage["level"],
    message: string,
    action?: ToastMessage["action"],
  ) => void;
  dismissToast: (toastId: string) => void;
}

const toastFromEvent = (event: AlertEvent): ToastMessage => ({
  id: event.id,
  level: event.level,
  message: event.message,
});

let eventsLoad: Promise<void> | null = null;

export const useEventsStore = create<EventsState>((set, get) => ({
  events: [],
  toasts: [],
  error: null,

  loadEvents: () => {
    if (eventsLoad) return eventsLoad;
    const beforeLoadIds = new Set(get().events.map((event) => event.id));
    const request = (async () => {
      try {
        const snapshot = await invoke<AlertEvent[]>("get_events");
        set((state) => {
          const arriving = state.events.filter((event) => !beforeLoadIds.has(event.id));
          const seen = new Set<string>();
          const events = [...arriving, ...snapshot].filter((event) => {
            if (seen.has(event.id)) return false;
            seen.add(event.id);
            return true;
          }).slice(0, 500);
          const knownIds = new Set(state.events.map((event) => event.id));
          const toastIds = new Set(state.toasts.map((toast) => toast.id));
          const newToasts = events.filter((event) => !knownIds.has(event.id) && !toastIds.has(event.id)).map(toastFromEvent);
          const unchanged = events.length === state.events.length && events.every((event, i) => event.id === state.events[i].id);
          if (unchanged && newToasts.length === 0 && state.error === null) return state;
          return {
            events: unchanged ? state.events : events,
            error: null,
            toasts: newToasts.length ? [...newToasts, ...state.toasts].slice(0, 5) : state.toasts,
          };
        });
      } catch (error) {
        set({ error: error instanceof Error ? error.message : String(error) });
      }
    })().finally(() => { if (eventsLoad === request) eventsLoad = null; });
    eventsLoad = request;
    return request;
  },

  attachAlertListeners: async () => {
    const unlistenEvent = await listen<AlertEvent>("alert-event", (event) => {
      const alert = event.payload;
      set((state) => ({
        events: [alert, ...state.events.filter((item) => item.id !== alert.id)].slice(0, 500),
        toasts: [toastFromEvent(alert), ...state.toasts].slice(0, 5),
      }));
    });
    const unlistenError = await listen<string>("alert-error", (event) => {
      const toast: ToastMessage = {
        id: crypto.randomUUID(),
        level: "error",
        message: event.payload,
      };
      set((state) => ({ toasts: [toast, ...state.toasts].slice(0, 5) }));
    });

    return () => {
      unlistenEvent();
      unlistenError();
    };
  },

  pushToast: (level, message, action) => {
    const toast: ToastMessage = {
      id: crypto.randomUUID(),
      level,
      message,
      action,
    };
    set((state) => ({ toasts: [toast, ...state.toasts].slice(0, 5) }));
  },

  dismissToast: (toastId) =>
    set((state) => ({
      toasts: state.toasts.filter((toast) => toast.id !== toastId),
    })),
}));
