# Copyright 2026 ZTransfer Contributors
# SPDX-License-Identifier: Apache-2.0
"""No radio. Replace only the platform result and new-address hint in Lab."""

import json
from pathlib import Path

STUB = """
// GENERATED EMULATOR FIXTURE. No wireless system calls.
export class HotspotRadio {
  private saved?: HotspotInvite;
  private connected: boolean = false;
  ready(host: string): void {
    if (host !== 'phone' && host !== 'pc') {
      throw new Error('ZT-LAB-RADIO-V1');
    }
  }
  async status(): Promise<P2pStatus> {
    return { idle: !this.connected, owner: this.connected, ip: '10.0.2.15' };
  }
  async details(): Promise<GroupDetails> {
    if (!this.saved) { throw new Error('Missing test group'); }
    return { owner: true, name: this.saved.ssid, password: this.saved.passphrase, ip: '10.0.2.15', id: 71 };
  }
  create(ticket: HotspotInvite): void {
    if (ticket.host !== 'phone') { throw new Error('Wrong host'); }
    this.saved = ticket;
    this.connected = true;
  }
  remove(): void {
    this.connected = false;
    this.saved = undefined;
  }
  async add(ticket: HotspotInvite): Promise<number> {
    if (ticket.host !== 'pc') { throw new Error('Wrong host'); }
    this.saved = ticket;
    return 42;
  }
  async join(id: number): Promise<void> {
    if (id !== 42) { throw new Error('Wrong network'); }
    this.connected = true;
  }
  async forget(id: number): Promise<void> {
    if (id !== 42) { throw new Error('Wrong network'); }
    this.remove();
  }
  async station(): Promise<StationDetails> {
    if (!this.saved || !this.connected) { throw new Error('Not connected'); }
    return { ssid: this.saved.ssid, address: 0x0f02000a, gateway: 0x0202000a, server: 0x0202000a };
  }
}
"""


def install_driver(project):
    base = Path(__file__).resolve().parents[2] / "test-artifacts"
    if project.parent != base or project.resolve() != project or not project.name.startswith("emulator-"):
        raise ValueError("Driver may only be generated under the disposable test-artifacts directory")
    cfg = json.loads((project / "AppScope/app.json5").read_text("utf-8"))
    if cfg["app"]["bundleName"] != "org.ztransfer.harmony.lab":
        raise ValueError("Refusing to replace actual radio in non-lab build")
    network = project / "entry/src/main/ets/network"
    radio = network / "HotspotRadio.ets"
    bridge = network / "NativeBridge.ets"
    for path in (radio, bridge):
        if path.resolve() != path or not path.is_file():
            raise ValueError("Unexpected linked fixture file")
    source = radio.read_text("utf8")
    prefix = source[source.index("import { HotspotInvite"):source.index("function wifiError")]
    radio.write_text(prefix + STUB, "utf8")
    # Substitute the lease hint only. The credential check and actual
    # TLS handshake still run through the ordinary N-API methods.
    text = bridge.read_text("utf8")
    a = text.index("    const query: HotspotAddressArgs =")
    b = text.index("\n  }", a)
    simulated = "    return owner === '10.0.2.15' && key.length === 20 && port > 0 ? '10.0.2.2' : '';"
    bridge.write_text(text[:a] + simulated + text[b:], "utf8")
    (project / "simulated-radio.txt").write_text("ZT-LAB-RADIO-V1", "ascii")
