#version 450
// 番号だけから、深さのちがう三角形をたくさん (決まった並び)
layout(push_constant) uniform P { uint frame; uint count; };
layout(location = 0) out vec3 color;
layout(location = 1) out vec2 uv;

uint mix32(uint x) {
    x = (x ^ (x >> 16)) * 0x7feb352du;
    x = (x ^ (x >> 15)) * 0x846ca68bu;
    return x ^ (x >> 16);
}

float unit(uint x) { return float(mix32(x) >> 8) / 16777216.0; }

void main() {
    uint i = uint(gl_InstanceIndex) * 8u + frame * 65536u;
    vec2 at = vec2(unit(i), unit(i + 1u)) * 2.0 - 1.0;
    float size = 0.05 + 0.25 * unit(i + 2u), turn = 6.2831853 * unit(i + 3u) + 2.0943951 * float(gl_VertexIndex);
    gl_Position = vec4(at + size * vec2(cos(turn), sin(turn)), unit(i + 4u), 1.0);
    color = vec3(unit(i + 5u), unit(i + 6u), unit(i + 7u));
    uv = vec2(gl_VertexIndex & 1, gl_VertexIndex >> 1);
}
