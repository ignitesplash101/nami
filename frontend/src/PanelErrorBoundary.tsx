import { Component } from "react";
import type { ErrorInfo, ReactNode } from "react";

interface PanelErrorBoundaryProps {
  /** Human-readable section name shown in the recovery banner. */
  panelName: string;
  lang?: "en" | "ja";
  /** Optional reset key (e.g. active scope or area); changing it clears a prior panel error. */
  resetKey?: string | number;
  /** Optional refetch/reload callback invoked on Retry so recovery actually reloads data. */
  onRetry?: () => void;
  /** Safe recovery route back to Overview (breaks reload crash loops). */
  onReturnOverview?: () => void;
  /** True when wrapping Overview itself — avoids looping back to the same failed Overview. */
  isOverview?: boolean;
  /** Alternate safe destination label + handler when already on Overview. */
  fallbackLabel?: string;
  onFallback?: () => void;
  children: ReactNode;
}

interface PanelErrorBoundaryState {
  hasError: boolean;
  message: string;
}

/** Panel-scoped ErrorBoundary so a malformed payload or runtime bug in one panel
 * shows a recoverable Retry / safe navigation card without crashing the rest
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
    this.props.onRetry?.();
  };

  render(): ReactNode {
    if (!this.state.hasError) return this.props.children;
    const isJa = this.props.lang === "ja";
    const showSafeAlt = this.props.isOverview && this.props.onFallback;
    const showOverviewBtn = !this.props.isOverview && this.props.onReturnOverview;
    return (
      <section
        className="card panel-error-card"
        role="alert"
        aria-live="assertive"
      >
        <div className="panel-error-head">
          <strong>
            {isJa
              ? `${this.props.panelName} の表示中に問題が発生しました`
              : `${this.props.panelName} could not be displayed`}
          </strong>
        </div>
        <p className="muted" style={{ margin: "6px 0 12px" }}>
          {isJa
            ? "他の画面や保存済みデータはそのまま維持されています。再試行するか別の画面へ移動してください。"
            : "Other workbench destinations and saved data remain intact. Retry loading this view or open another destination."}
        </p>
        <div className="wm-inline-row">
          <button type="button" className="primary-button" onClick={this.handleRetry}>
            {isJa ? "再試行" : "Retry"}
          </button>
          {showSafeAlt ? (
            <button
              type="button"
              className="ghost-button"
              onClick={() => {
                this.setState({ hasError: false, message: "" });
                this.props.onFallback?.();
              }}
            >
              {this.props.fallbackLabel ?? (isJa ? "ポートフォリオ管理を開く" : "Open Portfolios")}
            </button>
          ) : null}
          {showOverviewBtn ? (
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
        {this.state.message ? (
          <details className="panel-error-details" style={{ marginTop: 10 }}>
            <summary className="muted" style={{ cursor: "pointer", fontSize: "0.76rem" }}>
              {isJa ? "技術詳細" : "Technical details"}
            </summary>
            <p className="panel-error-detail" style={{ margin: "6px 0 0", fontSize: "0.78rem" }}>
              <code>{this.state.message}</code>
            </p>
          </details>
        ) : null}
      </section>
    );
  }
}
