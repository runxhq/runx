import { describe, expect, it } from "vitest";

import { serviceRecord } from "./service-records.js";

describe("service records", () => {
  it("reads a provider's record by its service name, and nothing else", () => {
    expect(serviceRecord("google")?.authorization?.token_endpoint).toBe("https://oauth2.googleapis.com/token");
    expect(serviceRecord("slack")?.authorization?.token_at).toBe("authed_user");
    expect(serviceRecord("nowhere")).toBeUndefined();
    expect(serviceRecord("toString")).toBeUndefined();
  });
});
