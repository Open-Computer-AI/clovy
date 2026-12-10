import { Component, type ErrorInfo, type ReactNode } from "react";

type Props = {
  children?: ReactNode;
  fallbackTitle?: string;
  compact?: boolean;
  onReset?: () => void;
};

type State = {
  error: Error | null;
};

/**
 * Prevents uncaught render exceptions from turning the Clovy window into a
 * blank screen. Supports both full-window and inline component boundaries.
 */
export class ErrorBoundary extends Component<Props, State> {
  state: State = { error: null };

  static getDerivedStateFromError(error: Error): State {
    return { error };
  }

  componentDidCatch(_error: Error, _info: ErrorInfo) {
    // Error details stay local inside the fallback card.
  }

  reset = () => {
    this.setState({ error: null });
    this.props.onReset?.();
  };

  render() {
    const { error } = this.state;
    if (!error) return this.props.children;
    const title = this.props.fallbackTitle ?? "Something went wrong in Clovy";
    const detail = error.message || "An unexpected rendering error occurred.";

    if (this.props.compact) {
      return (
        <div className="mossline-error-inline" role="alert">
          <div className="mossline-error-inline-text">
            <strong>{title}</strong>
            <span>{detail}</span>
          </div>
          <button type="button" className="mossline-button-secondary" onClick={this.reset}>
            Try again
          </button>
        </div>
      );
    }

    return (
      <main className="mossline-error-screen" role="alert">
        <div className="mossline-error-card">
          <h1>{title}</h1>
          <p>{detail}</p>
          <div className="mossline-error-actions">
            <button type="button" className="mossline-button-primary" onClick={this.reset}>
              Try again
            </button>
            <button
              type="button"
              className="mossline-button-secondary"
              onClick={() => window.location.reload()}
            >
              Reload Clovy
            </button>
          </div>
        </div>
      </main>
    );
  }
}
