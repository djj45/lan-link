import test from "node:test";
import assert from "node:assert/strict";

import {
  computeReconnectDelayMs,
  detectMobileDeviceLabel,
  extractTicketFromHash,
} from "../src/protocol/session_client.ts";

test("extracts single-use Pairing Ticket from URL hash fragment", () => {
  assert.equal(extractTicketFromHash("#ticket=tkt_991a2b"), "tkt_991a2b");
  assert.equal(extractTicketFromHash("#foo=1&ticket=tkt_abc&bar=2"), "tkt_abc");
  assert.equal(extractTicketFromHash(""), null);
  assert.equal(extractTicketFromHash("#ticket="), null);
});

test("computes bounded exponential backoff and detects mobile labels", () => {
  assert.equal(computeReconnectDelayMs(0), 400);
  assert.equal(computeReconnectDelayMs(1), 800);
  assert.equal(computeReconnectDelayMs(20), 8000);
  assert.equal(
    detectMobileDeviceLabel("Mozilla/5.0 (iPhone; CPU iPhone OS 18_0 like Mac OS X)"),
    "iPhone Safari",
  );
});
