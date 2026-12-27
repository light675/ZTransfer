// Copyright 2026 ZTransfer Contributors
// SPDX-License-Identifier: Apache-2.0

import { DiscoveredDevice } from '../network/NativeBridge';

export const HOTSPOT_PREFIX: string = 'ztransfer://hotspot/v1?';

export interface HotspotInvite {
  host: string;
  ssid: string;
  passphrase: string;
  fingerprint: string;
  token: string;
  port: number;
  expires: number;
}

// Accept only the format and generated names emitted by this application.
// A normal pairing QR never requests a Wi-Fi change.
export function decodeHotspot(raw: string, now: number): HotspotInvite {
  const pattern = /^ztransfer:\/\/hotspot\/v1\?h=(pc|phone)&s=(DIRECT-[A-HJ-NP-Z2-9]{2}-ZTransfer-[A-HJ-NP-Z2-9]{6})&k=([A-HJ-NP-Z2-9]{20})&f=([0-9a-f]{64})&t=([0-9a-f]{64})&p=([1-9][0-9]{0,4})&e=([0-9]{10})$/;
  const match = raw.length <= 321 ? pattern.exec(raw) : null;
  if (!match || match[0] !== raw || Number(match[6]) > 65535) {
    throw new Error('无法识别这个热点码，请在电脑端重新发起');
  }
  const expires = Number(match[7]);
  if (expires <= now || expires > now + 600) {
    throw new Error('热点码已过期或两端时间不一致，请重新发起');
  }
  return { host: match[1], ssid: match[2], passphrase: match[3], fingerprint: match[4],
    token: match[5], port: Number(match[6]), expires: expires };
}

export function privateHost(ip: string): boolean {
  const octets = ip.split('.');
  if (octets.length !== 4 || !octets.every((s: string) =>
    /^(0|[1-9][0-9]{0,2})$/.test(s) && Number(s) <= 255)) {
    return false;
  }
  const a = Number(octets[0]);
  const b = Number(octets[1]);
  return octets[3] !== '0' && octets[3] !== '255' &&
    (a === 10 || (a === 172 && b >= 16 && b <= 31) || (a === 192 && b === 168));
}

export function privateAddresses(value: number): string[] {
  const octets: number[] = [value & 255, (value >>> 8) & 255, (value >>> 16) & 255, (value >>> 24) & 255];
  const forward = octets.join('.');
  const reverse = octets.reverse().join('.');
  return [forward, reverse].filter((v: string) => privateHost(v));
}

// Limit automatic matching to the local hotspot segment and the advertised
// port. An unusual DHCP mask can still use a fresh ordinary QR after joining.
export function selectPcAddresses(ticket: HotspotInvite, local: string, gateways: string[],
  nearby: DiscoveredDevice[], since: number, answer: string = ''): string[] {
  if (!privateHost(local)) {
    return [];
  }
  const prefix = local.slice(0, local.lastIndexOf('.') + 1);
  const candidates: string[] = ticket.host === 'pc' ? gateways.slice() : [answer];
  nearby.forEach((device: DiscoveredDevice) => {
    if (device.port === ticket.port && device.last_seen_unix >= since) {
      candidates.push(device.host);
    }
  });
  const result: string[] = [];
  candidates.forEach((ip: string) => {
    if (result.length < 6 && privateHost(ip) && ip !== local && ip.startsWith(prefix) && result.indexOf(ip) < 0) {
      result.push(ip);
    }
  });
  return result;
}

export function linkCode(ticket: HotspotInvite, addresses: string[]): string {
  if (addresses.length === 0 || addresses.length > 6 || !addresses.every((v: string) => privateHost(v))) {
    throw new Error('等待电脑加入临时热点');
  }
  return 'ztransfer://qr/v1?f=' + ticket.fingerprint + '&t=' + ticket.token + '&p=' + ticket.port.toString() +
    '&a=' + addresses.join(',') + '&n=ZTransfer&e=' + ticket.expires.toString();
}

// A manual fallback may replace the token, address and port, but cannot
// silently replace the computer the user previously chose for this group.
export function matchingPc(code: string, expected: string): boolean {
  const prefix = 'ztransfer://qr/v1?';
  if (!code.startsWith(prefix) || code.length > 4096 || !/^[0-9a-f]{64}$/.test(expected)) {
    return false;
  }
  const ids = code.slice(prefix.length).split('&').filter((item: string) => item.startsWith('f='));
  return ids.length === 1 && ids[0].slice(2).toLowerCase() === expected;
}
