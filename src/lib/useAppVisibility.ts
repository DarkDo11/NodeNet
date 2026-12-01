import { useEffect, useState } from "react";
import { listen } from "@tauri-apps/api/event";
import { getCurrentWindow } from "@tauri-apps/api/window";

export function useAppVisibility() {
  const [visible, setVisible] = useState(document.visibilityState !== "hidden");
  useEffect(() => {
    let stopped = false;
    let revision = 0;
    const native = getCurrentWindow();
    const update = async () => {
      const current = ++revision;
      try {
        const [shown, minimized] = await Promise.all([native.isVisible(), native.isMinimized()]);
        if (!stopped && current === revision) setVisible(shown && !minimized && document.visibilityState !== "hidden");
      } catch { if (!stopped && current === revision) setVisible(document.visibilityState !== "hidden"); }
    };
    const changes = [
      native.onFocusChanged(() => { void update(); }),
      native.onResized(() => { void update(); }),
      listen<boolean>("app-visibility-changed", (event) => {
        if (event.payload) void update();
        else { revision++; setVisible(false); }
      }),
    ];
    document.addEventListener("visibilitychange", update);
    void update();
    return () => {
      stopped = true;
      document.removeEventListener("visibilitychange", update);
      for (const change of changes) void change.then((unlisten) => unlisten());
    };
  }, []);
  return visible;
}
