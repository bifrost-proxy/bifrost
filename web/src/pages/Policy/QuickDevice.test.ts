import { expect, it } from "vitest";
import { validGateway } from "./QuickDevice";

it.each(["sg.example.org", "192.168.1.2", "2001:db8::1", "::1", "ff::1"])(
  "accepts gateway %s",
  (host) => expect(validGateway(host)).toBe(true),
);
it.each([
  "",
  "localhost",
  "vpn.local",
  "name.invalid",
  "https://vpn.example.org",
  "sg.example.org:443",
  "bad..name",
  "0.0.0.0",
  "239.1.2.3",
  "::",
  "ff02::1",
  "10.1.2.300",
  "[::1]:443",
])("rejects gateway %s before provisioning", (host) =>
  expect(validGateway(host)).toBe(false),
);
