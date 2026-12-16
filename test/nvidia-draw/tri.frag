#version 450
// 計算が書いた絵 (tex) を、三角形の色にまぜる
layout(location = 0) in vec3 color;
layout(location = 1) in vec2 uv;
layout(location = 0) out vec4 pixel;
layout(set = 0, binding = 1) uniform sampler2D tex;

void main() { pixel = vec4(color * (0.3 + 0.7 * texture(tex, uv * 2.0).rgb), 1.0); }
