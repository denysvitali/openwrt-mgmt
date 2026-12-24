import { Button, Card, EmptyState } from "@mantine/core";
import { IconBug } from "@tabler/icons-react";
import { Component, type ReactNode } from "react";

/** Shows what went wrong in it, instead of nothing at all. */
export class Crash extends Component<
  {
    /** Another one gets a new chance. */
    view?: string;
    children: ReactNode;
  },
  { error?: string }
> {
  state: { error?: string } = {};

  static getDerivedStateFromError(e: unknown) {
    return { error: String(e) };
  }

  componentDidUpdate(before: { view?: string }) {
    if (before.view !== this.props.view && this.state.error !== undefined)
      this.setState({ error: undefined });
  }

  render() {
    if (this.state.error === undefined) return this.props.children;
    return (
      <Card role="alert">
        <EmptyState
          color="red"
          icon={<IconBug />}
          title="The portal has crashed"
          description={`Your routers are not affected. ${this.state.error}`}
        >
          <EmptyState.Actions>
            <Button onClick={() => location.reload()}>Reload</Button>
          </EmptyState.Actions>
        </EmptyState>
      </Card>
    );
  }
}
