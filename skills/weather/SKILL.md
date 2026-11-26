---
name: weather
description: Read a forecast at a point, or for a named place, from the run's weather provider (Open-Meteo anywhere, the National Weather Service in the US), and air quality from Open-Meteo, through governed, keyless HTTP calls.
---

# Weather

Fetch forecast and air-quality evidence through runx's governed connector
boundary. The skill never performs an ad-hoc fetch. Each provider stage is a
bounded, read-only HTTP method whose endpoint, inputs, status, authority
scope, and output packet are recorded in the sealed receipt.

A forecast is one act on two providers, so it is one step on the weather
slot: `provider` chooses `open-meteo` (the default, anywhere in the world) or
`national-weather-service` (a point in the US), and each reads its seven-day
forecast at a point as `forecast.read`. The National Weather Service reads
the gridpoint covering the point, then its forecast, inside that one read.
Naming a place and air quality are Open-Meteo's alone, and read from it.
Both connectors use public keyless endpoints; commercial Open-Meteo use needs
an appropriate plan and connector.

## Procedure

1. Run the default `place` method with `name` and any regional
   `location_context`. It reads Open-Meteo's geocoder once and asks the
   operating agent to select an actual returned candidate, or preserve
   unresolved ambiguity.
2. A bounded domain function binds that candidate id to the original provider
   record before any weather request. The record and native geocoding readback
   remain in `location`; request coordinates use four decimal places, which
   both providers take.
3. Read the requested `kind`: `forecast` (default) from the run's `provider`,
   or `air_quality` from Open-Meteo. Already resolved coordinates use the
   explicit `forecast` or `air_quality` method, bypassing geocoding and
   selection entirely.
4. Require a 2xx response and preserve the provider URL, timezone, generation
   time, current conditions, daily forecast, and receipt references.
5. Treat the result as context only. Any notification, scheduling change, or
   operational mutation requires a separate skill and authority gate.

## Inputs

- `name` (`place` and `locate`, required): city or place to resolve.
- `location_context` (`place`, optional): country, administrative area or other intent.
- `kind` (`place`, optional): `forecast` or `air_quality`, default `forecast`.
- `provider` (`place` and `forecast`, optional): `open-meteo` or `national-weather-service`, default `open-meteo`.
- `latitude`, `longitude` (`forecast` and `air_quality`, required): decimal
  degrees to at most four places.

## Output packets

The default returns `location` plus the requested provider operation evidence.
Ambiguous, unmatched or invalid selection returns its candidates and reason
without a weather request. `locate` retains raw geocoding candidates for workflows.
The explicit `forecast` method takes a selected latitude and longitude and
returns forecast evidence without geocoding again. `air_quality` likewise takes
coordinates directly. Each provider operation and its returned evidence remain
in the sealed receipt.

Preserve provider metadata and receipt references when passing either packet to
another skill. Do not convert provider evidence into high-stakes advice.

## Failure, retry, and stop conditions

- **Ambiguous or missing place:** return `needs_input`; do not silently choose a
  similarly named location.
- **Invalid coordinates:** return `needs_input`.
- **A US point the National Weather Service names no forecast for:** the read
  fails; choose `open-meteo` for points outside its coverage.
- **Non-2xx response, timeout, or rate limit:** return `needs_more_evidence`,
  preserve the failure in the receipt, and retry only under the caller's retry
  policy.
- **Stale or incomplete provider response:** return `needs_more_evidence`.
- **Life-safety, medical, aviation, maritime, or emergency use:** refuse and
  direct the caller to official channels.
- **Mutation requested from forecast evidence:** stop after the sealed read and
  require a separate authority-scoped action skill.

## Worked example

1. Run `locate` with `name: Shanghai`.
2. Select the result for Shanghai, China.
3. Run `forecast` using the sealed latitude and longitude.
4. Preserve both sealed receipts with the returned forecast evidence.

## Credits

Combined from two community contributions: the forecast skill (#63, @why123-boop) and the air-quality snapshot (#64, @yanziwei).

## Agent task: open-meteo-select-location

Uses: [Failure, retry, and stop conditions](#failure-retry-and-stop-conditions).

Read the actual geocoding results and the operator's location intent. Return
selection with decision selected, selected_id set to one returned integer id,
and a concise reason only when that candidate matches the intended location.
Never choose the first result merely because it is first, fabricate coordinates
or treat an unqualified common place name as unambiguous. Country and region
context can distinguish candidates; population alone cannot establish intent.
Otherwise return needs_input with selected_id null and name the missing region
or ambiguity. An empty candidate set is not evidence of missing weather.

The domain binding owns candidate identity and coordinate admission; the
connector owns all provider calls and readback. No notification or action is
part of this selection. The operator may call the existing coordinate phases
with a previously selected location instead of geocoding again.

Geocoding fields and commercial access are described in the
[Open-Meteo geocoding documentation](https://open-meteo.com/en/docs/geocoding-api).
