// SPDX-License-Identifier: GPL-3.0-or-later
// From a captured picture to the two planes of NV12. Kairo compiles this file when it starts, and
// draws every picture twice: with `luma` into the plane of Y, and with `chroma` into the plane of
// U and V, which has half the width and half the height.
//
// Every sample is the mean of the captured picture over the square that the sample stands for:
// - a sample of Y: the pixel it belongs to;
// - a sample of U and V: a square two pixels wide around the place that H.264 gives the sample.
// So nothing is blurred when the sizes are the same, and no captured pixel is skipped when the
// output is smaller. When it is larger, the square is one captured pixel wide, which blends the
// nearest pixels.
//
// Written for Kairo from:
// - Rec. ITU-R BT.709-6, items 3.2 to 3.4: brightness, the two colour differences, their codes;
// - Rec. ITU-T H.264 (08/2021), clause E.2.1 and figure E-1: a stream that doesn't say where its U
//   and V sit has them in the column of every second Y, halfway between two rows of Y;
// - Microsoft's documentation of Direct3D 11 and HLSL.

// The captured picture, or what hdr.hlsl made of one in HDR: red, green and blue from 0 to 1, still
// in sRGB's curve.
Texture2D<float4> picture : register(t0);

// `Place` in convert/plain.rs.
cbuffer Place : register(b0)
{
    float2 origin; // the picture's top left corner in the output
    float2 extent; // its width and height there
    float2 scale;  // how many captured pixels an output pixel is wide and high
    int2 last;     // the last captured column and row
};

// The target's corners are at 1 and -1. This triangle reaches past them and covers all of it.
static const float2 CORNERS[3] = { float2(-1, -1), float2(-1, 3), float2(3, -1) };

float4 cover(uint corner : SV_VertexID) : SV_Position
{
    return float4(CORNERS[corner], 0, 1);
}

// A captured pixel. Past an edge, the pixels at the edge repeat.
float3 pixel(int2 at)
{
    return picture.Load(int3(clamp(at, 0, last), 0)).rgb;
}

// Less than this much of a pixel doesn't show. Without it, rounding would make the squares reach
// into pixels they only touch.
static const float HAIR = 1.0 / 1024;

// The captured picture's mean colour in the square around `middle` that is `width` pixels wide. A
// pixel counts by how much of it is in the square.
float3 mean(float2 middle, float2 width)
{
    float2 from = middle - width / 2;
    float2 to = middle + width / 2;
    int2 first = (int2)floor(from + HAIR);
    int2 end = (int2)ceil(to - HAIR);
    float3 sum = 0;
    float covered = 0;
    [loop] for (int y = first.y; y < end.y; y++)
    {
        [loop] for (int x = first.x; x < end.x; x++)
        {
            float2 inside = min(to, float2(x, y) + 1) - max(from, float2(x, y));
            float weight = inside.x * inside.y;
            sum += weight * pixel(int2(x, y));
            covered += weight;
        }
    }
    return sum / covered;
}

// Nothing to scale, as for most captures. The two functions below then have the same sum written
// out: the loops take Windows' software renderer five times as long [CI, 2026-12-26].
bool same_size()
{
    return all(scale == 1);
}

// What a sample of Y stands for. `at` is the middle of its pixel, counted from the picture's
// corner in pixels of the output.
float3 at_luma(float2 at)
{
    float3 rgb;
    [branch] if (same_size())
    {
        rgb = pixel((int2)at);
    }
    else
    {
        rgb = mean(at * scale, max(scale, 1));
    }
    return rgb;
}

// What a sample of U and V stands for. `at` is the middle of its two by two pixels; H.264's place
// is half a pixel to the left of it, in the middle of the left column.
float3 at_chroma(float2 at)
{
    float3 rgb = 0;
    [branch] if (same_size())
    {
        // All of the left column, and half of the columns beside it.
        int2 left = (int2)at - 1;
        [unroll] for (int y = 0; y < 2; y++)
        {
            float3 beside = pixel(left + int2(-1, y)) + pixel(left + int2(1, y));
            rgb += (2 * pixel(left + int2(0, y)) + beside) / 8;
        }
    }
    else
    {
        rgb = mean((at - float2(0.5, 0)) * scale, max(2 * scale, 1));
    }
    return rgb;
}

// BT.709's item 3.2: brightness, from 0 to 1.
float brightness(float3 rgb)
{
    return dot(rgb, float3(0.2126, 0.7152, 0.0722));
}

// BT.709's item 3.3: how far blue and red are from the brightness, from -0.5 to 0.5.
float2 differences(float3 rgb)
{
    return (rgb.br - brightness(rgb)) / float2(1.8556, 1.5748);
}

// A code from 0 to 255 as the target takes it. Rounded here, since Direct3D lets a card round a
// little differently by itself.
float2 rounded(float2 code)
{
    return floor(code + 0.5) / 255;
}

// Whether a point of the output, counted from the picture's corner, is in the picture. The rest is
// black, and drawn too, so that nothing of an older picture stays.
bool in_picture(float2 at)
{
    return all(at > 0 && at < extent);
}

// The plane of Y. Codes from BT.709's item 3.4: black is 16 and white is 235.
float luma(float4 position : SV_Position) : SV_Target
{
    float2 at = position.xy - origin;
    float y = 0;
    [branch] if (in_picture(at))
    {
        y = brightness(at_luma(at));
    }
    return rounded(16 + 219 * y).x;
}

// The plane of U and V. Codes from item 3.4: no colour is 128, and the ends are 16 and 240.
float2 chroma(float4 position : SV_Position) : SV_Target
{
    float2 at = 2 * position.xy - origin;
    float2 uv = 0;
    [branch] if (in_picture(at))
    {
        uv = differences(at_chroma(at));
    }
    return rounded(128 + 224 * uv);
}
