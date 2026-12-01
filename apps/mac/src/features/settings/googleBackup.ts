import { listen } from "@tauri-apps/api/event";
import { useEffect } from "react";
import { reloadDocument } from "./transfer";

function inTauri() {
  return typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;
}

export function useGoogleBackupSync() {
  useEffect(() => {
    if (!inTauri()) return;
    let unlisten: (() => void) | undefined;
    void listen<{ changed: boolean }>("google-backup", (event) => {
      if (event.payload.changed) void reloadDocument();
    }).then((fn) => {
      unlisten = fn;
    });
    return () => {
      unlisten?.();
    };
  }, []);
}
