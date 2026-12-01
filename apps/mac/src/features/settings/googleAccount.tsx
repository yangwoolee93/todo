import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { useCallback, useEffect, useState } from "react";
import { createPortal } from "react-dom";
import { GlassButton } from "../../components/GlassButton";
import { cn } from "../../utils/cn";

type GoogleAuthStatus = {
  configured: boolean;
  connected: boolean;
  email: string | null;
  logging_in: boolean;
  drive_granted: boolean;
  syncing: boolean;
  last_run_at: number | null;
  last_added: number;
  last_updated: number;
  last_deleted: number;
  last_unchanged: boolean;
  last_saved: boolean;
};

type GoogleSyncReport = {
  added: number;
  updated: number;
  deleted: number;
  unchanged: boolean;
  changed: boolean;
  saved: boolean;
  last_run_at: number;
};

type Notice = { tone: "ok" | "error"; text: string } | null;

const EMPTY: GoogleAuthStatus = {
  configured: false,
  connected: false,
  email: null,
  logging_in: false,
  drive_granted: false,
  syncing: false,
  last_run_at: null,
  last_added: 0,
  last_updated: 0,
  last_deleted: 0,
  last_unchanged: false,
  last_saved: false,
};

function inTauri() {
  return typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;
}

function fromApi(data: GoogleAuthStatus): GoogleAuthStatus {
  return {
    configured: data.configured,
    connected: data.connected,
    email: data.email ?? null,
    logging_in: !!data.logging_in,
    drive_granted: data.drive_granted !== false,
    syncing: !!data.syncing,
    last_run_at: data.last_run_at ?? null,
    last_added: data.last_added ?? 0,
    last_updated: data.last_updated ?? 0,
    last_deleted: data.last_deleted ?? 0,
    last_unchanged: !!data.last_unchanged,
    last_saved: !!data.last_saved,
  };
}

function backupText(input: {
  added: number;
  updated: number;
  deleted: number;
  unchanged: boolean;
  saved: boolean;
}) {
  if (input.unchanged) return "같은 내용입니다.";
  const total = input.added + input.updated + input.deleted;
  if (total === 0 && input.saved) return "Drive에 저장했습니다.";
  return `추가 ${input.added} · 수정 ${input.updated} · 삭제 ${input.deleted}`;
}

function clock(value: number | null) {
  if (value == null) return null;
  const date = new Date(value);
  if (Number.isNaN(date.getTime())) return null;
  return date.toLocaleString("ko-KR", { dateStyle: "medium", timeStyle: "short" });
}

function textOf(error: unknown) {
  return error instanceof Error ? error.message : String(error);
}

const googleBtnClass = cn(
  "flex h-10 w-full items-center justify-center gap-3 rounded-full border text-sm font-medium",
  "bg-white text-[#1F1F1F] border-[#747775] hover:bg-[#F8F8F8]",
  "dark:bg-[#131314] dark:text-[#E3E3E3] dark:border-[#8E918F] dark:hover:bg-[#1F1F1F]",
);

export function GoogleAccountCard() {
  const [status, setStatus] = useState<GoogleAuthStatus>(EMPTY);
  const [ready, setReady] = useState(false);
  const [notice, setNotice] = useState<Notice>(null);
  const [logoutOpen, setLogoutOpen] = useState(false);

  const load = useCallback(async () => {
    if (!inTauri()) {
      setReady(true);
      return;
    }
    try {
      setStatus(fromApi(await invoke<GoogleAuthStatus>("get_google_auth_status")));
    } catch (error) {
      setNotice({ tone: "error", text: textOf(error) });
    } finally {
      setReady(true);
    }
  }, []);

  useEffect(() => {
    void load();
  }, [load]);

  useEffect(() => {
    if (!inTauri()) return;
    let unlisten: (() => void) | undefined;
    void listen<GoogleAuthStatus>("google-auth", (event) => {
      setStatus(fromApi(event.payload));
    }).then((fn) => {
      unlisten = fn;
    });
    return () => {
      unlisten?.();
    };
  }, []);

  useEffect(() => {
    if (!status.logging_in) return;
    const id = window.setInterval(() => {
      void load();
    }, 400);
    return () => window.clearInterval(id);
  }, [status.logging_in, load]);

  async function login() {
    if (!inTauri()) {
      setNotice({ tone: "error", text: "앱에서만 연결할 수 있습니다." });
      return;
    }
    if (status.logging_in) return;
    setNotice(null);
    setStatus((prev) => ({ ...prev, logging_in: true }));
    try {
      const next = fromApi(await invoke<GoogleAuthStatus>("google_login"));
      setStatus(next);
      if (!next.drive_granted) {
        setNotice({
          tone: "error",
          text: "Drive 권한을 허용해 주세요. 허용하면 동의 화면이 다시 열립니다.",
        });
        return;
      }
      setNotice({ tone: "ok", text: next.email ?? "연결되었습니다." });
    } catch (error) {
      await load();
      const text = textOf(error);
      if (text.includes("취소")) return;
      if (text) setNotice({ tone: "error", text });
    }
  }

  async function cancelLogin() {
    if (!status.logging_in || !inTauri()) return;
    await invoke("google_cancel_login");
  }

  async function sync() {
    if (!inTauri() || status.syncing || status.logging_in) return;
    setNotice(null);
    setStatus((prev) => ({ ...prev, syncing: true }));
    try {
      const report = await invoke<GoogleSyncReport>("google_sync");
      setNotice({
        tone: "ok",
        text: backupText(report),
      });
    } catch (error) {
      setNotice({ tone: "error", text: textOf(error) });
    } finally {
      await load();
    }
  }

  async function logout() {
    setLogoutOpen(false);
    if (status.logging_in || status.syncing || !inTauri()) return;
    try {
      setStatus(fromApi(await invoke<GoogleAuthStatus>("google_logout")));
      setNotice({ tone: "ok", text: "이 기기에서 로그아웃했습니다." });
    } catch (error) {
      setNotice({ tone: "error", text: textOf(error) });
    }
  }

  const hint = !ready
    ? ""
    : status.logging_in
      ? "브라우저에서 로그인 중"
      : !status.configured
        ? "apps/mac/.env 에 ARC_GOOGLE_CLIENT_ID 를 넣고 다시 실행하세요."
        : status.connected && !status.drive_granted
          ? "Drive 권한을 허용해 주세요. 허용하면 동의 화면이 다시 열립니다."
          : status.connected
            ? "Drive 권한이 있습니다."
            : "Google 계정으로 연결하고 Drive 권한을 받습니다.";

  return (
    <div className="mt-4 max-w-xl rounded-2xl border border-border bg-surface p-4">
      <p className="text-sm font-medium text-fg">계정</p>
      {!ready ? (
        <div className="mt-3 h-10 animate-pulse rounded-full bg-fg/5" />
      ) : status.connected ? (
        <div className="mt-3 flex flex-col gap-3">
          <div className="flex items-center gap-3">
            <GoogleGIcon />
            <span className="min-w-0 flex-1 truncate text-sm text-fg">
              {status.email ?? "Google 계정"}
            </span>
            <button
              type="button"
              className="shrink-0 text-sm text-fg-secondary hover:text-fg disabled:opacity-40"
              disabled={status.logging_in || status.syncing}
              onClick={() => setLogoutOpen(true)}
            >
              로그아웃
            </button>
          </div>
          {status.logging_in ? (
            <LoginPending onCancel={() => void cancelLogin()} />
          ) : (
            !status.drive_granted && (
              <button type="button" className={googleBtnClass} onClick={() => void login()}>
                <GoogleGIcon />
                Drive 권한 허용
              </button>
            )
          )}
        </div>
      ) : status.logging_in ? (
        <div className="mt-3">
          <LoginPending onCancel={() => void cancelLogin()} />
        </div>
      ) : (
        <button type="button" className={cn(googleBtnClass, "mt-3")} onClick={() => void login()}>
          <GoogleGIcon />
          Google 계정으로 로그인
        </button>
      )}
      {status.connected && status.drive_granted && !status.logging_in ? (
        <div className="mt-4 border-t border-border pt-4">
          <div className="flex items-center gap-2">
            <button
              type="button"
              className="inline-flex h-8 items-center rounded-full border border-border px-3 text-sm text-fg hover:bg-fg/5 disabled:opacity-40"
              disabled={status.syncing}
              aria-busy={status.syncing}
              onClick={() => void sync()}
            >
              {status.syncing ? "동기화 중" : "동기화"}
            </button>
            {status.syncing ? <SyncSpinner /> : null}
          </div>
          <p className="mt-3 text-xs text-fg-secondary">켜져 있는 동안 1시간마다 동기화합니다.</p>
          {status.last_run_at != null ? (
            <p className="mt-1 text-xs text-fg-secondary">
              {backupText({
                added: status.last_added,
                updated: status.last_updated,
                deleted: status.last_deleted,
                unchanged: status.last_unchanged,
                saved: status.last_saved,
              })}
              {clock(status.last_run_at) ? ` · ${clock(status.last_run_at)}` : ""}
            </p>
          ) : null}
        </div>
      ) : null}
      {hint ? <p className="mt-3 text-xs text-fg-secondary">{hint}</p> : null}
      {notice ? (
        <p
          className={cn("mt-2 text-xs", notice.tone === "error" ? "text-danger" : "text-fg-secondary")}
          role={notice.tone === "error" ? "alert" : "status"}
        >
          {notice.text}
        </p>
      ) : null}
      {logoutOpen ? (
        <ConfirmDialog
          title="로그아웃"
          body="이 기기에서 로그아웃합니다. Drive의 파일과 이 기기의 데이터는 그대로 둡니다."
          confirm="로그아웃"
          onCancel={() => setLogoutOpen(false)}
          onConfirm={() => void logout()}
        />
      ) : null}
    </div>
  );
}

function SyncSpinner() {
  return (
    <span
      className="h-3.5 w-3.5 animate-spin rounded-full border-2 border-fg/20 border-t-fg"
      aria-hidden="true"
    />
  );
}

function LoginPending({ onCancel }: { onCancel: () => void }) {
  return (
    <div className="flex flex-col gap-2">
      <button type="button" className={cn(googleBtnClass, "cursor-wait opacity-40")} disabled>
        <GoogleGIcon />
        로그인 중입니다
      </button>
      <button type="button" className="self-end text-sm text-fg-secondary hover:text-fg" onClick={onCancel}>
        취소
      </button>
    </div>
  );
}

function ConfirmDialog({
  title,
  body,
  confirm,
  onCancel,
  onConfirm,
}: {
  title: string;
  body: string;
  confirm: string;
  onCancel: () => void;
  onConfirm: () => void;
}) {
  return createPortal(
    <div className="fixed inset-0 z-50 flex items-center justify-center bg-fg/20" onMouseDown={onCancel}>
      <div
        role="dialog"
        aria-modal="true"
        aria-labelledby="google-logout-title"
        className="dialog-sm rounded-2xl border border-border bg-surface"
        onMouseDown={(event) => event.stopPropagation()}
      >
        <p id="google-logout-title" className="text-sm font-medium text-fg">
          {title}
        </p>
        <p className="mt-2 text-sm text-fg-secondary">{body}</p>
        <div className="mt-[1.143em] flex justify-end gap-[0.571em]">
          <GlassButton className="pad-sm text-sm" onClick={onCancel} autoFocus>
            취소
          </GlassButton>
          <GlassButton className="pad-sm text-sm" onClick={onConfirm}>
            {confirm}
          </GlassButton>
        </div>
      </div>
    </div>,
    document.body,
  );
}

function GoogleGIcon() {
  return (
    <svg className="h-5 w-5 shrink-0" viewBox="0 0 48 48" aria-hidden="true">
      <path
        fill="#EA4335"
        d="M24 9.5c3.54 0 6.71 1.22 9.21 3.6l6.85-6.85C35.9 2.38 30.47 0 24 0 14.62 0 6.51 5.38 2.56 13.22l7.98 6.19C12.43 13.72 17.74 9.5 24 9.5z"
      />
      <path
        fill="#4285F4"
        d="M46.98 24.55c0-1.57-.15-3.09-.38-4.55H24v9.02h12.94c-.58 2.96-2.26 5.48-4.78 7.18l7.73 6c4.51-4.18 7.09-10.36 7.09-17.65z"
      />
      <path
        fill="#FBBC05"
        d="M10.53 28.59c-.48-1.45-.76-2.99-.76-4.59s.27-3.14.76-4.59l-7.98-6.19C.92 16.46 0 20.12 0 24c0 3.88.92 7.54 2.56 10.78l7.97-6.19z"
      />
      <path
        fill="#34A853"
        d="M24 48c6.48 0 11.93-2.13 15.89-5.81l-7.73-6c-2.15 1.45-4.92 2.3-8.16 2.3-6.26 0-11.57-4.22-13.47-9.91l-7.98 6.19C6.51 42.62 14.62 48 24 48z"
      />
    </svg>
  );
}
