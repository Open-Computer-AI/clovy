import { fireEvent, render, screen } from "@testing-library/react";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";
import type { Connections } from "../mossline/model";
import type { ConnectInput } from "../mossline/onboarding/connected";

vi.mock("../mossline/onboarding/AgentsStep", () => ({
  AgentsStep: (props: { onBack: () => void; onContinue: () => void; onDeferSlack: () => void }) => (
    <div>
      <p>Agents step</p>
      <button type="button" onClick={props.onBack}>
        Agents back
      </button>
      <button type="button" onClick={props.onDeferSlack}>
        Defer slack
      </button>
      <button type="button" onClick={props.onContinue}>
        Agents continue
      </button>
    </div>
  ),
}));

import { Onboarding } from "../mossline/onboarding/Onboarding";

const none: ConnectInput = { connections: {}, slackReady: false };
const two: ConnectInput = {
  connections: {
    "dot-1": { label: "Connected", ready: true },
    boardy: { label: "Connected", ready: true },
  } as Connections,
  slackReady: false,
};
const realMatchMedia = window.matchMedia;

function setup(input: ConnectInput = none) {
  const onFinish = vi.fn();
  const view = render(
    <Onboarding
      input={input}
      face={(id) => <span data-face={id} />}
      recheck={vi.fn()}
      onFinish={onFinish}
    />,
  );
  return { ...view, onFinish };
}

describe("Onboarding", () => {
  beforeEach(() => localStorage.clear());
  afterEach(() => {
    window.matchMedia = realMatchMedia;
  });

  it("welcome then agents then ready", () => {
    const { container } = setup(two);
    expect(screen.getByText("Welcome to Clovy")).toBeTruthy();
    expect(
      screen.getByText("All your agents in one inbox. Connect the ones you use."),
    ).toBeTruthy();
    expect(container.querySelector(".mossline-welcome-blossom")).not.toBeNull();
    expect(container.querySelectorAll("[data-face]")).toHaveLength(0);
    expect(container.querySelector(".onboarding-progress")).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Get started" }));
    expect(screen.getByText("Agents step")).toBeTruthy();
    expect(container.querySelectorAll(".onboarding-progress-seg")).toHaveLength(2);
    fireEvent.click(screen.getByRole("button", { name: "Agents continue" }));
    expect(screen.getByText("Your inbox is ready")).toBeTruthy();
  });

  it("back from ready returns to agents, and from agents to welcome", () => {
    setup();
    fireEvent.click(screen.getByRole("button", { name: "Get started" }));
    fireEvent.click(screen.getByRole("button", { name: "Agents continue" }));
    fireEvent.click(screen.getByRole("button", { name: "Back" }));
    expect(screen.getByText("Agents step")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Agents back" }));
    expect(screen.getByText("Welcome to Clovy")).toBeTruthy();
  });

  it("resumes on agents after a restart", () => {
    localStorage.setItem("mossline:onboardingStep", JSON.stringify("agents"));
    setup();
    expect(screen.getByText("Agents step")).toBeTruthy();
  });

  it("get started remembers the step", () => {
    setup();
    fireEvent.click(screen.getByRole("button", { name: "Get started" }));
    expect(localStorage.getItem("mossline:onboardingStep")).toBe('"agents"');
  });

  it("counts connected agents on the ready screen", () => {
    const { container, onFinish } = setup(two);
    fireEvent.click(screen.getByRole("button", { name: "Get started" }));
    fireEvent.click(screen.getByRole("button", { name: "Agents continue" }));
    expect(screen.getByText("2 of 5 agents connected. Add the rest from Settings.")).toBeTruthy();
    expect(
      [...container.querySelectorAll("[data-face]")].map((n) => n.getAttribute("data-face")),
    ).toEqual(["dot", "boardy"]);
    expect(screen.queryByRole("button", { name: "Set up Slack" })).toBeNull();
    fireEvent.click(screen.getByRole("button", { name: "Open inbox" }));
    expect(onFinish).toHaveBeenCalledWith("dot-1");
  });

  it("skipping with nothing connected still finishes", () => {
    const { container, onFinish } = setup();
    fireEvent.click(screen.getByRole("button", { name: "Get started" }));
    fireEvent.click(screen.getByRole("button", { name: "Agents continue" }));
    expect(screen.getByText("You can connect agents anytime")).toBeTruthy();
    expect(screen.getByText("Open Settings when you are ready.")).toBeTruthy();
    expect(container.querySelectorAll("[data-muted] [data-face]")).toHaveLength(5);
    fireEvent.click(screen.getByRole("button", { name: "Open inbox" }));
    expect(onFinish).toHaveBeenCalledWith(null);
  });

  it("set up slack finishes into the slack view", () => {
    const { onFinish } = setup();
    fireEvent.click(screen.getByRole("button", { name: "Get started" }));
    fireEvent.click(screen.getByRole("button", { name: "Defer slack" }));
    fireEvent.click(screen.getByRole("button", { name: "Agents continue" }));
    fireEvent.click(screen.getByRole("button", { name: "Set up Slack" }));
    expect(onFinish).toHaveBeenCalledWith("instinctSlack");
  });

  it("without WebGL2 the welcome blossom falls back to the Clovy tile", () => {
    const { container } = setup();
    expect(container.querySelector(".mossline-welcome-blossom canvas")).toBeNull();
    expect(container.querySelector(".mossline-welcome-blossom .clovy-app-tile")).not.toBeNull();
  });

  it("reduced motion shows the faces without animation", () => {
    window.matchMedia = vi.fn().mockImplementation((query: string) => ({
      matches: query.includes("reduce"),
      media: query,
      addEventListener: vi.fn(),
      removeEventListener: vi.fn(),
    })) as unknown as typeof window.matchMedia;
    const { container } = setup();
    fireEvent.click(screen.getByRole("button", { name: "Get started" }));
    fireEvent.click(screen.getByRole("button", { name: "Agents continue" }));
    expect(container.querySelectorAll("[data-face]")).toHaveLength(5);
    expect(container.querySelectorAll("[data-animate]")).toHaveLength(0);
  });

  it("faces arrive one after another", () => {
    const { container } = setup();
    fireEvent.click(screen.getByRole("button", { name: "Get started" }));
    fireEvent.click(screen.getByRole("button", { name: "Agents continue" }));
    const delays = [...container.querySelectorAll<HTMLElement>("[data-animate]")].map(
      (n) => n.style.animationDelay,
    );
    expect(delays).toEqual(["0ms", "120ms", "240ms", "360ms", "480ms"]);
  });
});
