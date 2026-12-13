import { Component } from "react";
import type { ErrorInfo, ReactNode } from "react";

interface PanelErrorBoundaryProps {
  /** Human-readable section name shown in the recovery banner. */
  panelName: string;
  lang?: "en" | "ja";
  /** Optional reset key (e.g. active scope or area); changing it clears a prior panel error. */
  resetKey?: string | number;
  /** Safe recovery route back to Overview (breaks reload crash loops). */
  onReturnOverview?: () => void;
  children: ReactNode;
}

interface PanelErrorBoundaryState {
  hasError: boolean;
  message: string;
}

/** Panel-scoped ErrorBoundary so a malformed payload or runtime bug in one panel
 * shows a recoverable Retry / Return to Overview card without crashing the rest
 * of the workbench or losing unsaved inputs in other tabs. */
export class PanelErrorBoundary extends Component<
  PanelErrorBoundaryProps,
  PanelErrorBoundaryState
> {
  state: PanelErrorBoundaryState = { hasError: false, message: "" };

  static getDerivedStateFromError(error: unknown): PanelErrorBoundaryState {
    const message =
      error instanceof Error && error.message
        ? error.message
        : "Unexpected rendering error in this panel.";
    return { hasError: true, message };
  }

  componentDidUpdate(prevProps: PanelErrorBoundaryProps): void {
    if (this.state.hasError && prevProps.resetKey !== this.props.resetKey) {
      this.setState({ hasError: false, message: "" });
    }
  }

  componentDidCatch(error: Error, info: ErrorInfo): void {
    console.error(`[nami panel error: ${this.props.panelName}]`, error, info.componentStack);
  }

  private handleRetry = (): void => {
    this.setState({ hasError: false, message: "" });
  };

  render(): ReactNode {
    if (!this.state.hasError) return this.props.children;
    const isJa = this.props.lang === "ja";
    return (
      <section
        className="card panel-error-card"
        role="alert"
        aria-live="assertive"
      >
        <div className="panel-error-head">
          <strong>
            {isJa
              ? `${this.props.panelName} の表示中にエラーが発生しました`
              : `${this.props.panelName} hit a recoverable error`}
          </strong>
        </div>
        <p className="muted" style={{ margin: "6px 0 12px" }}>
          {isJa
            ? "他のワークベンチ画面や保存済みデータは影響を受けていません。再試行するか概要画面へ戻ってください。"
            : "Other workbench areas and saved data remain intact. Retry this panel or return safely to Overview."}
        </p>
        {this.state.message ? (
          <p className="panel-error-detail" style={{ margin: "0 0 12px", fontSize: "0.82rem" }}>
            <code>{this.state.message}</code>
          </p>
        ) : null}
        <div className="wm-inline-row">
          <button type="button" className="primary-button" onClick={this.handleRetry}>
            {isJa ? "再試行" : "Retry"}
          </button>
          {this.props.onReturnOverview ? (
            <button
              type="button"
              className="ghost-button"
              onClick={() => {
                this.setState({ hasError: false, message: "" });
                this.props.onReturnOverview?.();
              }}
            >
              {isJa ? "概要へ戻る" : "Return to Overview"}
            </button>
          ) : null}
        </div>
      </section>
    );
  }
}
