// The developer panel's run inspection over the web home's example (`e2e/fixture-server.sh`),
// in a real browser: a model call's request and response in full, readable or raw, and copied;
// the model's thinking; a team whose members ran at once, nested by parent; a refused call and
// a failed delegation marked as failed; and the home served for inspection, with no control
// that acts. `DEVELOPER_E2E_SHOTS` names a folder for light and dark screenshots.
import { mkdirSync } from "node:fs";
import { join } from "node:path";
import { expect, test } from "@playwright/test";
import type { Page } from "@playwright/test";

const shots = process.env.DEVELOPER_E2E_SHOTS;

async function shoot(page: Page, name: string) {
  if (!shots) return;
  mkdirSync(shots, { recursive: true });
  for (const scheme of ["light", "dark"] as const) {
    await page.emulateMedia({ colorScheme: scheme });
    await page.screenshot({ path: join(shots, `${name}-${scheme}.png`), fullPage: false });
  }
}

test.use({ viewport: { width: 1440, height: 900 } });

test("a model call shows its whole request and response, readable or raw, with the thinking", async ({ page, context }) => {
  await context.grantPermissions(["clipboard-read", "clipboard-write"]);
  await page.goto("/ui/fixture.html?screen=developer");
  const tree = page.getByRole("tree", { name: "Steps of this run" });
  await expect(tree.getByRole("treeitem")).toHaveCount(12);
  // One row per model call: no call_llm row beside its generation.
  await expect(tree.getByRole("treeitem", { name: /call_llm|model call/ })).toHaveCount(0);

  await tree.getByRole("treeitem", { name: /claude-opus-5-5/ }).first().click();
  const inspector = page.getByRole("complementary", { name: "claude-opus-5-5" });
  await expect(inspector.getByText("call_llm › chat claude-opus-5-5")).toBeVisible();
  const request = inspector.getByRole("region", { name: "Request" });
  await expect(request.locator(".dv-part pre", { hasText: "Checkout feels slow since this morning" })).toBeVisible();
  const response = inspector.getByRole("region", { name: "Response" });
  await expect(response.getByText("Thinking")).toBeVisible();
  await expect(response.locator(".dv-part-thinking pre", { hasText: "Measure before touching anything" })).toBeVisible();
  await shoot(page, "request-readable");

  await request.getByRole("button", { name: "Raw" }).click();
  await expect(request.getByText('"contents": [', { exact: false })).toBeVisible();
  await request.getByRole("button", { name: "Copy the request" }).click();
  await expect(request.getByRole("button", { name: "Copy the request" })).toHaveText("Copied");
  const copied = await page.evaluate(() => navigator.clipboard.readText());
  expect(JSON.parse(copied).contents[1].parts[0].text).toContain("Checkout feels slow");
  await shoot(page, "request-raw");
});

test("the home served for inspection nests concurrent members by parent and marks what failed", async ({ page }) => {
  await page.goto("/ui/fixture.html?screen=inspect");
  const tree = page.getByRole("tree", { name: "Steps of this run" });
  await expect(tree.getByRole("treeitem")).toHaveCount(11);
  await expect(page.getByRole("button", { name: /stop all/i })).toHaveCount(0);
  await expect(page.getByRole("textbox", { name: /message/i })).toHaveCount(0);
  await expect(page.getByRole("group", { name: "This run" })).toContainText("2 failed");

  // Scout and Critic ran at once; each one's calls stay under its own delegation.
  const levels = await tree.getByRole("treeitem").evaluateAll((items) =>
    items.map((item) => `${item.getAttribute("aria-level")} ${item.querySelector(".dv-tree-label")?.textContent}`),
  );
  expect(levels).toEqual([
    "1 research",
    "2 lead",
    "3 claude-opus-5-5",
    "3 → scout",
    "4 claude-sonnet-5-5",
    "4 web_search",
    "4 claude-sonnet-5-5",
    "3 → critic",
    "4 claude-sonnet-5-5",
    "4 model call",
    "3 claude-opus-5-5",
  ]);
  await expect(tree.getByRole("treeitem", { name: /→ critic/ })).toContainText("failed");

  await tree.getByRole("treeitem", { name: /model call/ }).click();
  const inspector = page.getByRole("complementary", { name: "model call" });
  await expect(inspector.getByText("Failed", { exact: true })).toBeVisible();
  await expect(inspector.getByText("spend.limit_exceeded").first()).toBeVisible();
  await expect(inspector.getByRole("note").first()).toContainText("RunConfig::record_payloads");
  await shoot(page, "inspect-failed-call");

  // The graph reads Critic as failed, and the panel moves to another session.
  await expect(page.getByRole("group", { name: "Agents and how they hand work to each other" }).getByRole("button", { name: /critic/ })).toContainText("Failed");
  await page.getByLabel("Session").selectOption("s-ops");
  await expect(tree.getByRole("treeitem")).toHaveCount(12);
});
