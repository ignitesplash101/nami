import { useState } from "react";
import type { RefObject } from "react";
import { Lock, LogOut, Shield, Unlock } from "lucide-react";
import { ApiError, lock, toApiError, unlock } from "../api";
import { ErrorNotice } from "../ErrorNotice";
import { useLanguage } from "../i18n";
import { OpenSourceInterest } from "./OpenSourceInterest";
import type { AccessResponse } from "../types";

export function AccessPanel({
  access,
  onAccessChange,
  passcodeInputRef
}: {
  access: AccessResponse | null;
  onAccessChange: (access: AccessResponse, opts?: { intentional?: boolean }) => void;
  passcodeInputRef?: RefObject<HTMLInputElement>;
}) {
  const { t, lang } = useLanguage();
  const [passcode, setPasscode] = useState("");
  const [totpCode, setTotpCode] = useState("");
  const [busy, setBusy] = useState(false);
  const [message, setMessage] = useState<ApiError | string | null>(null);
  const isAdmin = access?.access_mode === "admin";
  const mfaRequired = Boolean(access?.mfa_required);

  async function handleUnlock() {
    setBusy(true);
    setMessage(null);
    try {
      const response = await unlock(passcode, mfaRequired ? totpCode : undefined);
      onAccessChange(response, { intentional: true });
      setPasscode("");
      setTotpCode("");
    } catch (exc) {
      setMessage(toApiError(exc));
    } finally {
      setBusy(false);
    }
  }

  async function handleLock() {
    setBusy(true);
    try {
      const response = await lock();
      onAccessChange(response, { intentional: true });
    } catch (exc) {
      setMessage(toApiError(exc));
    } finally {
      setBusy(false);
    }
  }

  return (
    <section className="panel access-panel">
      <div className="panel-title">
        {isAdmin ? <Unlock size={16} /> : <Lock size={16} />}
        <span>{isAdmin ? t("Admin mode") : t("Visitor mode")}</span>
      </div>
      <p className="muted">
        {isAdmin
          ? t("Unrestricted controls are enabled for this browser session.")
          : t("Visitors can run any scenario on the sample portfolios.")}
      </p>
      {isAdmin ? (
        <button className="ghost-button" onClick={handleLock} disabled={busy}>
          <LogOut size={15} /> {t("Return to visitor mode")}
        </button>
      ) : (
        <>
          <OpenSourceInterest />
          <details className="access-login">
            <summary>{lang === "ja" ? "管理者ログイン" : "Admin sign in"}</summary>
          <form
            className="unlock-row"
            onSubmit={(event) => {
              event.preventDefault();
              if (passcode && !busy && access?.admin_available) void handleUnlock();
            }}
          >
            <input
              ref={passcodeInputRef}
              value={passcode}
              onChange={(event) => setPasscode(event.target.value)}
              type="password"
              autoComplete="current-password"
              placeholder={t("Admin passcode")}
              aria-label={t("Admin passcode")}
              aria-invalid={Boolean(message)}
              aria-describedby={message ? "unlock-message" : undefined}
              disabled={!access?.admin_available || busy}
            />
            {mfaRequired ? (
              <input
                value={totpCode}
                onChange={(event) => setTotpCode(event.target.value.replace(/\D/g, "").slice(0, 6))}
                type="text"
                inputMode="numeric"
                autoComplete="one-time-code"
                placeholder={lang === "ja" ? "6桁TOTPコード" : "6-digit TOTP"}
                aria-label={lang === "ja" ? "認証コード (TOTP)" : "Authenticator TOTP code"}
                disabled={!access?.admin_available || busy}
              />
            ) : null}
            <button
              type="submit"
              disabled={
                !passcode ||
                (mfaRequired && totpCode.trim().length < 6) ||
                busy ||
                !access?.admin_available
              }
            >
              <Shield size={15} /> {t("Unlock")}
            </button>
          </form>
          </details>
        </>
      )}
      {message ? <ErrorNotice variant="inline" error={message} id="unlock-message" /> : null}
    </section>
  );
}
