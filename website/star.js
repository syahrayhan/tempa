// The Perihelion star: a full-screen triangle, one 3D noise texture and a colour ramp taken from the logo.

const VERTEX = `#version 300 es
void main() {
  vec2 p = vec2(gl_VertexID == 1 ? 3. : -1., gl_VertexID == 2 ? 3. : -1.);
  gl_Position = vec4(p, 0., 1.);
}`;

const FRAGMENT = `#version 300 es
precision highp float;
precision highp sampler3D;
uniform sampler3D noiseMap;
uniform vec2 size;    // canvas pixels
uniform vec3 star;    // centre x, centre y, radius, in CSS pixels
uniform float time, scale, gain;
out vec4 color;

const float N = 64.;

float noise(vec3 p) {
  p = p * N + .5;
  vec3 i = floor(p), f = p - i;
  f = f * f * f * (f * (f * 6. - 15.) + 10.);
  return texture(noiseMap, (i + f - .5) / N).r;
}

// An octave fades to its own average once its features are smaller than a pixel, so a small star never shimmers.
float layers(vec3 p, float freq, int octaves, float pixel) {
  float amp = .5, sum = 0., all = 0.;
  for (int i = 0; i < octaves; i++) {
    float keep = smoothstep(.5, .12, freq * pixel);
    if (keep > 0.) sum += amp * keep * noise(p * freq / 8.);
    all += amp;
    p = p.yzx + vec3(1.7, 9.2, 4.1);
    freq *= 2.03;
    amp *= .52;
  }
  return sum / all;
}

float ridges(vec3 p, float freq, int octaves, float pixel) {
  float amp = .5, sum = 0., all = 0.;
  for (int i = 0; i < octaves; i++) {
    float keep = smoothstep(.5, .12, freq * pixel), v = .77;
    if (keep > 0.) v = mix(v, 1. - abs(noise(p * freq / 8.)), keep);
    sum += amp * v * v * v;
    all += amp;
    p = p.yzx + vec3(3.1, 1.2, 7.4);
    freq *= 2.07;
    amp *= .55;
  }
  return sum / all;
}

vec3 heat(float x) {
  vec3 c = mix(vec3(.012, .003, .002), vec3(.2, .036, .01), smoothstep(0., .22, x));
  c = mix(c, vec3(.72, .165, .024), smoothstep(.18, .46, x));
  c = mix(c, vec3(1., .345, .07), smoothstep(.42, .68, x));
  c = mix(c, vec3(1., .6, .25), smoothstep(.66, .92, x));
  c = mix(c, vec3(1., .87, .62), smoothstep(.9, 1.3, x));
  return c + max(x - 1.3, 0.) * vec3(.5, .5, .45);
}

vec3 surface(vec2 d, float r, float pixel) {
  float z = sqrt(max(0., 1. - r * r)), t = time * .012;
  vec3 n = vec3(d.x, -d.y, z);
  n.xy = mat2(.9394, -.3429, .3429, .9394) * n.xy;
  float c = cos(t), s = sin(t);
  n.xz = mat2(c, -s, s, c) * n.xz;
  float grazing = pixel / max(z, .12);
  vec3 warp = vec3(
    layers(n + vec3(0., 0., t * 2.), 3.5, 3, pixel),
    layers(n.zxy + vec3(t * 1.6, 3., 0.), 3.5, 3, pixel),
    layers(n.yzx + vec3(5., 0., -t * 1.8), 3.5, 3, pixel));
  vec3 q = n + warp * .16;
  float region = layers(q + vec3(2., t, 0.), 2.2, 3, pixel);
  float cells = layers(q + warp * .05 + vec3(0., 0., t * 3.), 9., 6, grazing);
  float threads = ridges(q + warp * .09 + vec3(t * 2.4, 0., 0.), 6.5, 6, grazing);
  float hot = smoothstep(.05, .62, region);
  float x = .13 + .22 * cells + .66 * threads * threads + .46 * hot * (.35 + threads);
  x -= .2 * smoothstep(-.05, -.5, region);
  x += .5 * pow(1. - z, 2.6) + .62 * pow(1. - z, 12.);
  return heat(max(x, 0.));
}

vec3 corona(vec2 d, float r, float pixel) {
  float h = max(r - 1., 0.), t = time * .012;
  float px = h * star.z, reach = pow(star.z / 1000., .62) * 1000.;
  vec3 u = vec3(d / max(r, 1e-4), 0.);
  float broad = layers(u + vec3(0., 0., h * 1.1 - t * 1.2), 5., 4, pixel) * .5 + .5;
  float fine = layers(u + vec3(0., 0., h * 3. - t * 2.), 22., 4, pixel) * .5 + .5;
  float g = 1.05 * exp(-px / (reach * .0085))
    + .44 * exp(-px / (reach * .03)) * (.35 + 1.1 * fine)
    + .2 * exp(-px / (reach * .085)) * (.25 + 1.3 * broad)
    + .04 * exp(-px / (reach * .26)) * (.3 + 1.2 * broad * broad);
  vec3 q = vec3(u.xy * (1. + h * 2.2), h * 2. + t * .6);
  q.xy += .05 * vec2(noise(q * 2.1), noise(q.zxy * 2.1 + .3));
  float loops = exp(-px / (reach * .03)) * smoothstep(.12, .55, layers(u + vec3(0., 0., t * .5), 3.1, 2, pixel)) * smoothstep(.42, .86, ridges(q, 16., 4, pixel));
  return g * mix(vec3(1., .24, .045), vec3(1., .64, .33), smoothstep(.2, 1.05, g)) + loops * vec3(1.4, .42, .1);
}

void main() {
  vec2 p = vec2(gl_FragCoord.x, size.y - gl_FragCoord.y) / scale;
  vec2 d = (p - star.xy) / star.z;
  float r = length(d), pixel = 1. / (star.z * scale), edge = 1.5 * pixel;
  // Too far out to light a pixel.
  if ((r - 1.) * star.z > 1500. * pow(star.z / 1000., .62)) { color = vec4(0.); return; }
  vec3 c = vec3(0.);
  float disc = 0.;
  if (r < 1. + edge) {
    disc = smoothstep(1. + edge, 1. - edge, r);
    c = surface(d, r, pixel) * disc;
  }
  if (r > 1. - edge) c += corona(d, r, pixel) * smoothstep(1. - edge, 1. + edge, r);
  c *= gain * 1.12;
  c = mix(c, .78 + .22 * (1. - exp(-(c - .78) / .22)), step(.78, c));
  c += (fract(sin(dot(gl_FragCoord.xy, vec2(12.9898, 78.233))) * 43758.5453) - .5) / 255.;
  c = max(c, 0.);
  color = vec4(c, clamp(max(disc, max(c.r, max(c.g, c.b))), 0., 1.));
}`;

// Gradient noise that repeats after eight cells, between about -1 and 1.
function noiseTexture(size = 64, cells = 8) {
  let state = 7;
  const random = () => ((state = (Math.imul(state ^ (state >>> 15), 2246822519) + 0x9e3779b9) | 0) >>> 0) / 4294967296;
  const gradients = new Float32Array(cells ** 3 * 3);
  for (let i = 0; i < gradients.length; i += 3) {
    const z = random() * 2 - 1, a = random() * Math.PI * 2, r = Math.sqrt(1 - z * z);
    gradients.set([r * Math.cos(a), r * Math.sin(a), z], i);
  }
  const dot = (x, y, z, dx, dy, dz) => {
    const i = ((x % cells) + (y % cells) * cells + (z % cells) * cells * cells) * 3;
    return gradients[i] * dx + gradients[i + 1] * dy + gradients[i + 2] * dz;
  };
  const fade = (t) => t * t * t * (t * (t * 6 - 15) + 10), lerp = (a, b, t) => a + (b - a) * t;
  const out = new Float32Array(size ** 3);
  let o = 0;
  for (let z = 0; z < size; z++) for (let y = 0; y < size; y++) for (let x = 0; x < size; x++) {
    const px = (x * cells) / size, py = (y * cells) / size, pz = (z * cells) / size;
    const ix = px | 0, iy = py | 0, iz = pz | 0, fx = px - ix, fy = py - iy, fz = pz - iz, u = fade(fx), v = fade(fy);
    const row = (dy, dz) => lerp(dot(ix, iy + dy, iz + dz, fx, fy - dy, fz - dz), dot(ix + 1, iy + dy, iz + dz, fx - 1, fy - dy, fz - dz), u);
    out[o++] = 1.6 * lerp(lerp(row(0, 0), row(1, 0), v), lerp(row(0, 1), row(1, 1), v), fade(fz));
  }
  return out;
}

/** Returns a `draw` function for the canvas, or null when the browser cannot run the star. */
export function createStar(canvas) {
  const gl = canvas.getContext('webgl2', { alpha: true, antialias: false, powerPreference: 'low-power', failIfMajorPerformanceCaveat: true });
  if (!gl) return null;
  const program = gl.createProgram();
  for (const [type, source] of [[gl.VERTEX_SHADER, VERTEX], [gl.FRAGMENT_SHADER, FRAGMENT]]) {
    const shader = gl.createShader(type);
    gl.shaderSource(shader, source);
    gl.compileShader(shader);
    gl.attachShader(program, shader);
  }
  gl.linkProgram(program);
  if (!gl.getProgramParameter(program, gl.LINK_STATUS)) throw new Error(`Star shader: ${gl.getProgramInfoLog(program)}`);
  gl.useProgram(program);
  gl.bindVertexArray(gl.createVertexArray());
  gl.bindTexture(gl.TEXTURE_3D, gl.createTexture());
  gl.texImage3D(gl.TEXTURE_3D, 0, gl.R16F, 64, 64, 64, 0, gl.RED, gl.FLOAT, noiseTexture());
  gl.texParameteri(gl.TEXTURE_3D, gl.TEXTURE_MIN_FILTER, gl.LINEAR);
  const at = Object.fromEntries(['size', 'star', 'time', 'scale', 'gain'].map((name) => [name, gl.getUniformLocation(program, name)]));

  return ({ x, y, r, time, scale, gain }) => {
    const width = Math.round(canvas.clientWidth * scale), height = Math.round(canvas.clientHeight * scale);
    if (canvas.width !== width || canvas.height !== height) { canvas.width = width; canvas.height = height; }
    gl.viewport(0, 0, width, height);
    gl.uniform2f(at.size, width, height);
    gl.uniform3f(at.star, x, y, r);
    gl.uniform1f(at.time, time);
    gl.uniform1f(at.scale, scale);
    gl.uniform1f(at.gain, gain);
    gl.drawArrays(gl.TRIANGLES, 0, 3);
  };
}
