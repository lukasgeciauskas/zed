// Astryx patch R67: GPUI's WebGL2 programs compiled while the page downloads its module.
//
// wgpu's WebGL2 backend compiles and links GPUI's ten programs one at a time when the
// renderer starts, and waits for each before the next (`getProgramParameter`), so the
// browser's shader compiler (in Chrome, ANGLE translating to HLSL and D3D compiling it) runs
// one program after another on the start's critical path: 1.6 s on the machine measured,
// whatever the page's own CPU.
//
// A page that is about to load the WebGL2 module calls `prewarm(file)` with
// `webgl_programs.json`, which lies beside this file. Its programs are compiled and linked
// on a context of their own, all at once (KHR_parallel_shader_compile), while the module
// downloads, and each link's result is read when it is ready, which files the program in
// the browser's program cache. When wgpu then links the same program, the browser finds it
// there: the renderer starts in a quarter of the time. The browser keeps that cache between
// visits, so a page that has compiled these programs once (the file's hash, remembered in
// localStorage) does not again: on a repeat visit the work would only compete with the
// app's own start.
//
// The cache knows a program by its sources and the extensions enabled on the context, so
// the sources are what naga writes for wgpu-hal (gpui_wgpu's test
// webgl_programs_file_is_current keeps the file current) and the extensions are the ones
// glow enables on wgpu's context. A browser that keeps no such cache, or a program whose
// source differs, costs a compile beside the download and nothing more: nothing waits for
// this. Without KHR_parallel_shader_compile it does nothing, as reading a link's result
// would hold the page until the link is done.

// What glow 0.18's WebGL2 context asks for when it is made (its web_sys.rs), and so what
// wgpu's context has enabled when it compiles GPUI's shaders.
const EXTENSIONS = [
  'ANGLE_instanced_arrays',
  'EXT_blend_minmax',
  'EXT_color_buffer_float',
  'EXT_color_buffer_half_float',
  'EXT_disjoint_timer_query',
  'EXT_disjoint_timer_query_webgl2',
  'EXT_float_blend',
  'EXT_frag_depth',
  'EXT_shader_texture_lod',
  'EXT_sRGB',
  'EXT_texture_compression_bptc',
  'EXT_texture_compression_rgtc',
  'EXT_texture_filter_anisotropic',
  'KHR_parallel_shader_compile',
  'OES_element_index_uint',
  'OES_fbo_render_mipmap',
  'OES_standard_derivatives',
  'OES_texture_float',
  'OES_texture_float_linear',
  'OES_texture_half_float',
  'OES_texture_half_float_linear',
  'OES_vertex_array_object',
  'OVR_multiview2',
  'WEBGL_color_buffer_float',
  'WEBGL_compressed_texture_astc',
  'WEBGL_compressed_texture_etc',
  'WEBGL_compressed_texture_etc1',
  'WEBGL_compressed_texture_pvrtc',
  'WEBGL_compressed_texture_s3tc',
  'WEBGL_compressed_texture_s3tc_srgb',
  'WEBGL_debug_renderer_info',
  'WEBGL_debug_shaders',
  'WEBGL_depth_texture',
  'WEBGL_draw_buffers',
  'WEBGL_lose_context',
];

const REMEMBERED = 'gpui:webgl-programs';

// Resolves to true once every program is linked (and so cached, where the browser keeps a
// cache), or to false when nothing was compiled.
export function prewarm(file) {
  const programs = file && file.programs;
  return new Promise((resolve) => {
    try {
      if (file.hash && localStorage.getItem(REMEMBERED) === file.hash) return resolve(false);
    } catch {}
    let gl = null;
    try {
      gl = document.createElement('canvas').getContext('webgl2', { antialias: false });
    } catch {}
    if (!gl) return resolve(false);
    for (const name of EXTENSIONS) gl.getExtension(name);
    const parallel = gl.getExtension('KHR_parallel_shader_compile');
    if (!parallel || !Array.isArray(programs) || programs.length === 0) return resolve(false);
    const shaders = [];
    const linked = programs.map(({ vertex, fragment }) => {
      const program = gl.createProgram();
      for (const [type, source] of [[gl.VERTEX_SHADER, vertex], [gl.FRAGMENT_SHADER, fragment]]) {
        const shader = gl.createShader(type);
        gl.shaderSource(shader, source);
        gl.compileShader(shader);
        gl.attachShader(program, shader);
        shaders.push(shader);
      }
      gl.linkProgram(program);
      return program;
    });
    let pending = linked;
    const poll = () => {
      if (gl.isContextLost()) return resolve(false);
      pending = pending.filter((program) => !gl.getProgramParameter(program, parallel.COMPLETION_STATUS_KHR));
      if (pending.length > 0) return setTimeout(poll, 16);
      for (const program of linked) {
        gl.getProgramParameter(program, gl.LINK_STATUS);
        gl.deleteProgram(program);
      }
      for (const shader of shaders) gl.deleteShader(shader);
      const lose = gl.getExtension('WEBGL_lose_context');
      if (lose) lose.loseContext();
      try {
        if (file.hash) localStorage.setItem(REMEMBERED, file.hash);
      } catch {}
      resolve(true);
    };
    setTimeout(poll, 16);
  });
}
