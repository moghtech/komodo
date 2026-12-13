import { Alert, Button, Code, Group, Stack, Text } from "@mantine/core";
import { Component, ErrorInfo, ReactNode } from "react";
import { ICONS } from "@/lib/icons";
import i18n from "@/lib/i18n";

export interface ErrorBoundaryProps {
  children: ReactNode;
  /** What fails to show, eg. "this page". */
  label: string;
  /** Shows the children again when this changes (eg. the route). */
  resetKey?: unknown;
  /** More ways out shown with the error, eg. removing what fails. */
  actions?: ReactNode;
}

interface ErrorBoundaryState {
  failed: boolean;
  error: unknown;
  resetKey: unknown;
}

/**
 * Shows an error thrown while rendering the children in their place.
 * Without a boundary, React unmounts the whole app on a render error,
 * leaving a blank page.
 */
export default class ErrorBoundary extends Component<
  ErrorBoundaryProps,
  ErrorBoundaryState
> {
  state: ErrorBoundaryState = {
    failed: false,
    error: undefined,
    resetKey: this.props.resetKey,
  };

  static getDerivedStateFromError(error: unknown): Partial<ErrorBoundaryState> {
    return { failed: true, error };
  }

  static getDerivedStateFromProps(
    props: ErrorBoundaryProps,
    state: ErrorBoundaryState,
  ): Partial<ErrorBoundaryState> | null {
    if (props.resetKey !== state.resetKey) {
      return { failed: false, error: undefined, resetKey: props.resetKey };
    }
    return null;
  }

  componentDidCatch(error: unknown, info: ErrorInfo) {
    console.error(
      `Failed to show ${this.props.label}:`,
      error,
      info.componentStack,
    );
  }

  render() {
    if (!this.state.failed) return this.props.children;
    const { error } = this.state;
    const message =
      error instanceof Error ? `${error.name}: ${error.message}` : String(error);
    return (
      <Alert
        color="red"
        icon={<ICONS.Alert size="1.3rem" />}
        title={i18n.t("common:failedToShow", { label: this.props.label })}
      >
        <Stack gap="sm">
          <Code block style={{ whiteSpace: "pre-wrap" }}>
            {message}
          </Code>
          <Text size="sm" c="dimmed">
            {i18n.t("common:seeConsole")}
          </Text>
          <Group gap="sm">
            <Button
              variant="outline"
              onClick={() => this.setState({ failed: false, error: undefined })}
            >
              {i18n.t("common:tryAgain")}
            </Button>
            <Button variant="outline" onClick={() => location.reload()}>
              {i18n.t("common:reloadPage")}
            </Button>
            {this.props.actions}
          </Group>
        </Stack>
      </Alert>
    );
  }
}
