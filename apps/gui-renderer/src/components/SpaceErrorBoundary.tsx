// SPDX-License-Identifier: Apache-2.0

import { Component, type ReactNode } from "react";
import { Button } from "react-aria-components";

type SpaceErrorBoundaryProps = {
  spaceLabel?: string;
  resetKey?: string | number;
  onReturnHome?: () => void;
  children: ReactNode;
};

type SpaceErrorBoundaryState = {
  error: Error | null;
};

export class SpaceErrorBoundary extends Component<
  SpaceErrorBoundaryProps,
  SpaceErrorBoundaryState
> {
  override state: SpaceErrorBoundaryState = { error: null };

  static getDerivedStateFromError(error: Error): SpaceErrorBoundaryState {
    return { error };
  }

  override componentDidUpdate(prevProps: SpaceErrorBoundaryProps): void {
    if (this.state.error !== null && prevProps.resetKey !== this.props.resetKey) {
      this.setState({ error: null });
    }
  }

  override componentDidCatch(): void {
    // Error captured in state for user-facing recovery without polluting console/DOM secrets.
  }

  private readonly handleRetry = (): void => {
    this.setState({ error: null });
  };

  private readonly handleReturnHome = (): void => {
    this.setState({ error: null });
    this.props.onReturnHome?.();
  };

  override render(): ReactNode {
    const { error } = this.state;
    if (!error) {
      return this.props.children;
    }

    return (
      <section className="space-error-boundary" role="alert">
        <h2>
          {this.props.spaceLabel
            ? `Impossible d’afficher ${this.props.spaceLabel}`
            : "Impossible d’afficher cet espace"}
        </h2>
        <p className="space-error-boundary-detail">
          Une erreur inattendue est survenue dans cette vue. Les données du daemon restent intactes.
        </p>
        <div className="space-error-boundary-actions">
          <Button className="control-button control-button-primary" onPress={this.handleRetry}>
            Réessayer
          </Button>
          {this.props.onReturnHome ? (
            <Button className="control-button" onPress={this.handleReturnHome}>
              Retour à l’Accueil
            </Button>
          ) : null}
        </div>
        {error.message ? (
          <details className="space-muted">
            <summary>Détails techniques</summary>
            <code className="mono">{error.message}</code>
          </details>
        ) : null}
      </section>
    );
  }
}
