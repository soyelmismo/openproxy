import { describe, expect, it } from 'vitest';
import { formatRequestAge, parseRequestTime, requestGrayscale } from './request-age.js';

describe('request age', () => {
  it.each([
    [-1_000, '0s ago'], [1_999, '1s ago'], [59_999, '59s ago'], [60_000, '1m ago'],
    [180_000, '3m ago'], [14_400_000, '4h ago'], [518_400_000, '6d ago'],
    [2_591_999_999, '29d ago'], [5_184_000_000, '2mo ago'], [NaN, '—'],
  ])('formats %s ms as %s', (ms, label) => expect(formatRequestAge(ms)).toBe(label));

  it('handles RFC 3339 and interprets SQLite timestamps as UTC', () => {
    const utc = Date.UTC(2026, 10, 5, 1, 2, 3);
    expect(parseRequestTime('2026-11-05 01:02:03')).toBe(utc);
    expect(parseRequestTime('2026-11-05T01:02:03Z')).toBe(utc);
    expect(parseRequestTime('2026-11-04T20:02:03-05:00')).toBe(utc);
    expect(parseRequestTime('')).toBeNaN();
  });

  it('fades incrementally and is fully gray at five minutes', () => {
    expect(requestGrayscale(-1_000)).toBe('0%');
    expect(requestGrayscale(150_000)).toBe('50%');
    expect(parseFloat(requestGrayscale(299_999))).toBeLessThan(100);
    expect(requestGrayscale(300_000)).toBe('100%');
    expect(requestGrayscale(600_000)).toBe('100%');
    expect(requestGrayscale(NaN)).toBe('100%');
  });
});
