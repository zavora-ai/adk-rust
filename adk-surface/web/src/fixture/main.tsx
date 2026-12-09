// The screens over the example of spec 3.3 §5.1, for `npm run dev` at /ui/fixture.html and
// for the screenshots beside the spec's images. Not part of the built page.
import { StrictMode } from "react";
import type { ReactNode } from "react";
import { createRoot } from "react-dom/client";
import { App } from "../App";
import { PhoneApp } from "../phone/PhoneApp";
import type { Section } from "../route";
import { Voice } from "../screens/Voice";
import { TrayPanel } from "../tray/TrayPanel";
import { Website } from "../website/Website";
import { agentsFixture } from "./agents";
import { Inspect } from "../developer/Inspect";
import { DeveloperFixture, InspectFixture } from "./developer";
import { FixtureClient, fixtureSeams, releaseCard, takeOverCard } from "./fixture";
import { genuiFixture } from "./genui";
import { phoneFixture } from "./phone";
import { TrayFixture } from "./tray";
import { VerbsFixture, VerbsHomeFixture, snoozeCard, verbsSeams, verbsVoiceDevices } from "./verbs";
import { VoiceFixtureClient, fixtureDevices } from "./voice";
import { WebsiteFixture } from "./website";
import { workflowFixture } from "./workflow";
import { VisionHomeFixture, visionPhoneFixture } from "./vision";
import type { VisionState } from "./vision";
import { CORRECTING, ViewerHomeFixture, viewerPhoneFixture, viewerPlaceOf } from "./viewer";
import type { ViewerState } from "./viewer";
import { CameraActionsBoard, CameraHomeFixture, cameraPhoneFixture, cameraPlaceOf } from "./camera";
import type { CameraBoardState } from "./camera";
import "../styles/fonts.css";
import "../styles/tokens.css";
import "../styles/app.css";

const params = new URLSearchParams(window.location.search);
const section = (params.get("section") ?? "threads") as Section;
// `?verbs` puts News digest and Water plants in Coming up, with Snooze (spec 3.3 §2 item 7).
const client = params.has("verbs") ? new VerbsHomeFixture() : new FixtureClient();
// `?takeOver` adds Household's take over (spec 3.3 §8.2) to the example.
if (params.has("takeOver")) client.hold(takeOverCard());
// `?detail` gives Code's release a feature's line under its details (spec 3.3 §7.1).
if (params.has("detail")) {
  client.hold({ ...releaseCard(), detail: { text: "From the invoice-run workflow", linkText: "Open in Runs", href: "/ui/runs" } });
}
// `?verbs&card` adds Finance's request to snooze News digest (spec 3.3 §7.1).
if (params.has("verbs") && params.has("card")) client.hold(snoozeCard());
// The phone's screen (spec 3.3 §5.4): `&phone=decide` its high-risk decision, `&phone=pair`
// its pairing, `&phone=long` a command cut short, `&phone=takeOver` a take over,
// `&phone=unreachable` a read that fails, else Decisions.
const phone = phoneFixture(params.get("phone"));
// `?screen=` shows another surface's screen over its own example: one line per surface.
const screens: Record<string, () => ReactNode> = {
  agents: () => agentsFixture(params, client),
  tray: () => <TrayPanel client={new TrayFixture()} />,
  phone: () => <PhoneApp client={phone.client} initial={phone.initial} />,
  voice: () => <Voice client={new VoiceFixtureClient()} devices={fixtureDevices()} onEnd={() => undefined} />,
  // `&voice=pending|done|cancelled|ambiguous`: a spoken snooze (spec 3.3 §5.6).
  voiceVerbs: () => (
    <Voice
      client={new VoiceFixtureClient()}
      devices={verbsVoiceDevices(params.get("voice"))}
      onEnd={() => undefined}
      screenActions
    />
  ),
  // `&fresh` starts at the setup code.
  website: () => <Website client={new WebsiteFixture({ fresh: params.has("fresh") })} onThreads={() => undefined} />,
  // The Runs tab (spec 3.3 §12): `&runs=s-7f21` opens it, `&run=done` or `fork` picks the run.
  workflow: () => (
    <App client={client} seams={fixtureSeams()} initialSection="developer" workflow={workflowFixture(params, client)} />
  ),
  // The developer view of a run (spec 3.3 §12): three agents, one call held for the person.
  developer: () => {
    try {
      window.localStorage.setItem("adk.home.developer.user", "you");
    } catch {
      // Without storage the view reads the trace alone.
    }
    return <App client={new DeveloperFixture()} seams={fixtureSeams()} initialSection="developer" />;
  },
  // The home served for inspecting runs (`HomeOptions::inspect_only`): the panel alone, over a
  // team whose members ran at once, one of them refused by a spend limit.
  inspect: () => <Inspect client={new InspectFixture()} />,
  // Agent-drawn UI (spec 3.3 §6.1 `genui`): `&genui=form|sent|display|refused|states|…`.
  genui: () => genuiFixture(params),
  // Approve with the image (spec 3.7 §8.2):
  // `&vision=pending|parked|purged|several|allRedacted|decided|changed`.
  vision: () => {
    const state = (params.get("vision") ?? "pending") as VisionState;
    return <App client={new VisionHomeFixture(state)} seams={fixtureSeams()} initialSection="threads" initialAgent="desk" />;
  },
  // The annotated viewer (spec 3.7 §8.2, X12): `&viewer=document|photo|video|compare|empty|correct`.
  viewer: () => {
    const state = (params.get("viewer") ?? "document") as ViewerState;
    const place = viewerPlaceOf(state);
    return (
      <App
        client={new ViewerHomeFixture(state)}
        seams={fixtureSeams()}
        initialSection="threads"
        initialViewer={{ place, correction: state === "correct" ? CORRECTING : undefined }}
      />
    );
  },
  viewerPhone: () => {
    const fixture = viewerPhoneFixture();
    return <PhoneApp client={fixture.client} initial={fixture.initial} />;
  },
  // The live camera surface (spec 3.7 §8.2): `&camera=live|stepped-down|quota-exhausted|
  // source-lost|switched-off|stop-all|several-sources|zone-and-card`.
  camera: () => {
    const state = (params.get("camera") ?? "live") as CameraBoardState;
    if (state === "zone-and-card") return <CameraActionsBoard />;
    return (
      <App
        client={new CameraHomeFixture(state)}
        seams={fixtureSeams()}
        initialSection="threads"
        initialCamera={cameraPlaceOf(state)}
      />
    );
  },
  cameraPhone: () => {
    const fixture = cameraPhoneFixture((params.get("camera") ?? "live") as CameraBoardState);
    return <PhoneApp client={fixture.client} initial={fixture.initial} />;
  },
  visionPhone: () => {
    const fixture = visionPhoneFixture((params.get("vision") ?? "pending") as VisionState);
    return <PhoneApp client={fixture.client} initial={fixture.initial} />;
  },
};
const screen = screens[params.get("screen") ?? ""];
const root = document.getElementById("root");
if (root) {
  createRoot(root).render(
    <StrictMode>
      {screen ? (
        screen()
      ) : (
        <App
          client={client}
          seams={params.has("verbs") ? verbsSeams(fixtureSeams()) : fixtureSeams()}
          takeOver={{ provide: (card) => client.takeOver(card) }}
          initialSection={section}
          verbs={params.has("verbs") ? new VerbsFixture(params.get("verbs")) : undefined}
        />
      )}
    </StrictMode>,
  );
}
