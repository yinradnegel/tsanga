# Incident Report 09
Date: 2026-12-03
Affected component: auth-gateway-v2
Error code: ERR_TOKEN_CLOCK_SKEW_409
Root cause: NTP drift of 140 seconds on auth-gateway-v2 caused JWT validation rejections until chrony resynced.
Mitigation: Enforce monotonic skew alert threshold at 5 seconds.
