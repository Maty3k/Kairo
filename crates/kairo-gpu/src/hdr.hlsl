// SPDX-License-Identifier: GPL-3.0-or-later
// From a picture of a monitor in HDR to one in SDR, of the same size. Kairo compiles this file when
// it starts, and nv12.hlsl goes on with the result as with every other picture.
//
// Up to a knee nothing changes. Above it, brightness rolls off, so that the most the monitor can
// show becomes white. Every pixel is worked out by itself: a broken value doesn't reach the pixels
// beside it or the picture after it.
//
// Written for Kairo from:
// - Report ITU-R BT.2408-9 (03/2026), annex 5: the curve (EETF), and how a pixel follows it by its
//   brightest colour (maxRGB). The curve was in Report ITU-R BT.2390 until its edition 8 (2020);
// - Rec. ITU-R BT.2100-3 (02/2025), table 4: PQ, which the curve is made for;
// - IEC 61966-2-1: sRGB's codes;
// - Microsoft's documentation of Direct3D 11 and HLSL, and "Use DirectX with Advanced Color on
//   high/standard dynamic range displays" for scRGB.

// What the monitor shows, as light: BT.709's red, green and blue, where 1 is 80 nits. A colour that
// BT.709 doesn't have is below 0 in one or two of them.
Texture2D<float4> picture : register(t0);

// `Curve` in convert/plain.rs. A brightness of 1 is 10,000 nits, as in PQ.
cbuffer Curve : register(b0)
{
    float white;  // SDR white's brightness, which becomes the output's white
    float knee;   // the brightness up to which nothing changes
    float source; // the monitor's peak in PQ, which is always above white's
    float target; // SDR white in PQ, as a part of `source`: the annex's maxLum
};

// `pow` takes nothing below 0. Nothing in here ever is, and where the compiler doesn't see that,
// `abs` tells it.

// BT.2100's table 4.
static const float M1 = 2610.0 / 16384;
static const float M2 = 2523.0 / 4096 * 128;
static const float C1 = 3424.0 / 4096;
static const float C2 = 2413.0 / 4096 * 32;
static const float C3 = 2392.0 / 4096 * 32;

// A brightness in PQ, both from 0 to 1: the table's EOTF turned round.
float pq(float brightness)
{
    float power = pow(brightness, M1);
    return pow((C1 + C2 * power) / (1 + C3 * power), M2);
}

// The brightness that PQ's `signal` stands for: the table's EOTF.
float from_pq(float signal)
{
    float power = pow(abs(signal), 1 / M2);
    return pow(abs(max(power - C1, 0) / (C2 - C3 * power)), 1 / M1);
}

// A brightness above the knee, rolled off: the annex's steps with its names, for a black of 0 on
// both sides. Then b is 0, and step 3 adds nothing for it.
float rolled_off(float brightness)
{
    float e1 = min(pq(brightness) / source, 1);
    float ks = 1.5 * target - 0.5;
    float t = (e1 - ks) / (1 - ks);
    float t2 = t * t;
    float t3 = t2 * t;
    float e2 = (2 * t3 - 3 * t2 + 1) * ks
             + (t3 - 2 * t2 + t) * (1 - ks)
             + (-2 * t3 + 3 * t2) * target;
    return from_pq(e2 * source);
}

// sRGB's codes for light, both from 0 to 1.
float3 srgb(float3 light)
{
    return light <= 0.0031308 ? 12.92 * light : 1.055 * pow(abs(light), 1 / 2.4) - 0.055;
}

// The pixel in SDR: sRGB's codes from 0 to 1.
float4 sdr(float4 position : SV_Position) : SV_Target
{
    float3 light = picture.Load(int3(position.xy, 0)).rgb * (80.0 / 10000);
    // Each colour by itself, before anything mixes them. Below 0 is outside of BT.709 and becomes
    // 0. So does what isn't a number, as when Direct3D writes it into a format without such a thing
    // ("Data conversion rules"): `max` then gives the other value. `clamp` could give anything.
    light = min(max(light, 0), 1);
    float brightest = max(light.r, max(light.g, light.b));
    [branch] if (brightest > knee)
    {
        // All three by the same factor, so that the colour stays the same.
        light *= rolled_off(brightest) / brightest;
    }
    // White is where the curve ends, so nothing is above it.
    return float4(srgb(light / white), 1);
}
