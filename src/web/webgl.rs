//! Hardware-accelerated Direct3D 11 + D3DCompile WebGL 1.0 / WebGL 2.0 backend.

use crate::web::dom::CanvasBuffer;
use crate::web::gpu::shared_d3d11_device;
use std::collections::{BTreeMap, HashMap};
use std::ffi::c_void;
use windows::core::{Interface, BOOL, PCSTR};
use windows::Win32::Foundation::{HMODULE, RECT};
use windows::Win32::Graphics::Direct3D::Fxc::{D3DCompile, D3DCOMPILE_OPTIMIZATION_LEVEL1};
use windows::Win32::Graphics::Direct3D::{
    ID3DBlob, ID3DInclude, D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP,
    D3D_FEATURE_LEVEL_11_0, D3D_PRIMITIVE_TOPOLOGY, D3D_PRIMITIVE_TOPOLOGY_LINELIST,
    D3D_PRIMITIVE_TOPOLOGY_LINESTRIP, D3D_PRIMITIVE_TOPOLOGY_POINTLIST,
    D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST, D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11BlendState, ID3D11Buffer, ID3D11ClassLinkage,
    ID3D11DepthStencilState, ID3D11DepthStencilView, ID3D11Device, ID3D11DeviceContext,
    ID3D11InputLayout, ID3D11Multithread, ID3D11PixelShader, ID3D11RasterizerState,
    ID3D11RenderTargetView, ID3D11SamplerState, ID3D11ShaderResourceView, ID3D11Texture2D,
    ID3D11VertexShader, D3D11_BIND_CONSTANT_BUFFER, D3D11_BIND_DEPTH_STENCIL,
    D3D11_BIND_INDEX_BUFFER, D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE,
    D3D11_BIND_VERTEX_BUFFER, D3D11_BLEND, D3D11_BLEND_BLEND_FACTOR, D3D11_BLEND_DESC,
    D3D11_BLEND_DEST_ALPHA, D3D11_BLEND_DEST_COLOR, D3D11_BLEND_INV_BLEND_FACTOR,
    D3D11_BLEND_INV_DEST_ALPHA, D3D11_BLEND_INV_DEST_COLOR, D3D11_BLEND_INV_SRC_ALPHA,
    D3D11_BLEND_INV_SRC_COLOR, D3D11_BLEND_ONE, D3D11_BLEND_OP, D3D11_BLEND_OP_ADD,
    D3D11_BLEND_OP_MAX, D3D11_BLEND_OP_MIN, D3D11_BLEND_OP_REV_SUBTRACT, D3D11_BLEND_OP_SUBTRACT,
    D3D11_BLEND_SRC_ALPHA, D3D11_BLEND_SRC_ALPHA_SAT, D3D11_BLEND_SRC_COLOR, D3D11_BLEND_ZERO,
    D3D11_BUFFER_DESC, D3D11_CLEAR_DEPTH, D3D11_CLEAR_STENCIL, D3D11_COMPARISON_ALWAYS,
    D3D11_COMPARISON_EQUAL, D3D11_COMPARISON_FUNC, D3D11_COMPARISON_GREATER,
    D3D11_COMPARISON_GREATER_EQUAL, D3D11_COMPARISON_LESS, D3D11_COMPARISON_LESS_EQUAL,
    D3D11_COMPARISON_NEVER, D3D11_COMPARISON_NOT_EQUAL, D3D11_CPU_ACCESS_READ,
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CULL_BACK, D3D11_CULL_FRONT, D3D11_CULL_MODE,
    D3D11_CULL_NONE, D3D11_DEPTH_STENCILOP_DESC, D3D11_DEPTH_STENCIL_DESC,
    D3D11_DEPTH_WRITE_MASK_ALL, D3D11_DEPTH_WRITE_MASK_ZERO, D3D11_FILL_SOLID, D3D11_FILTER,
    D3D11_FILTER_MIN_LINEAR_MAG_MIP_POINT, D3D11_FILTER_MIN_MAG_MIP_LINEAR,
    D3D11_FILTER_MIN_MAG_MIP_POINT, D3D11_FILTER_MIN_POINT_MAG_LINEAR_MIP_POINT, D3D11_FLOAT32_MAX, D3D11_INPUT_ELEMENT_DESC,
    D3D11_INPUT_PER_VERTEX_DATA, D3D11_MAPPED_SUBRESOURCE, D3D11_MAP_READ, D3D11_RASTERIZER_DESC,
    D3D11_RENDER_TARGET_BLEND_DESC, D3D11_SAMPLER_DESC, D3D11_SDK_VERSION, D3D11_STENCIL_OP_KEEP,
    D3D11_SUBRESOURCE_DATA, D3D11_TEXTURE2D_DESC, D3D11_TEXTURE_ADDRESS_CLAMP,
    D3D11_TEXTURE_ADDRESS_MIRROR, D3D11_TEXTURE_ADDRESS_MODE, D3D11_TEXTURE_ADDRESS_WRAP,
    D3D11_USAGE_DEFAULT, D3D11_USAGE_STAGING, D3D11_VIEWPORT,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_D24_UNORM_S8_UINT,
    DXGI_FORMAT_R16G16B16A16_SINT, DXGI_FORMAT_R16G16B16A16_SNORM, DXGI_FORMAT_R16G16B16A16_UINT,
    DXGI_FORMAT_R16G16B16A16_UNORM, DXGI_FORMAT_R16G16_SINT, DXGI_FORMAT_R16G16_SNORM,
    DXGI_FORMAT_R16G16_UINT, DXGI_FORMAT_R16G16_UNORM, DXGI_FORMAT_R16_SINT, DXGI_FORMAT_R16_SNORM,
    DXGI_FORMAT_R16_UINT, DXGI_FORMAT_R16_UNORM, DXGI_FORMAT_R32G32B32A32_FLOAT,
    DXGI_FORMAT_R32G32B32A32_SINT, DXGI_FORMAT_R32G32B32A32_UINT, DXGI_FORMAT_R32G32B32_FLOAT,
    DXGI_FORMAT_R32G32B32_SINT, DXGI_FORMAT_R32G32B32_UINT, DXGI_FORMAT_R32G32_FLOAT,
    DXGI_FORMAT_R32G32_SINT, DXGI_FORMAT_R32G32_UINT, DXGI_FORMAT_R32_FLOAT, DXGI_FORMAT_R32_SINT,
    DXGI_FORMAT_R32_UINT, DXGI_FORMAT_R8G8B8A8_SINT, DXGI_FORMAT_R8G8B8A8_SNORM,
    DXGI_FORMAT_R8G8B8A8_UINT, DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_R8G8_SINT,
    DXGI_FORMAT_R8G8_SNORM, DXGI_FORMAT_R8G8_UINT, DXGI_FORMAT_R8G8_UNORM, DXGI_FORMAT_R8_SINT,
    DXGI_FORMAT_R8_SNORM, DXGI_FORMAT_R8_UINT, DXGI_FORMAT_R8_UNORM, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{IDXGIAdapter, IDXGIDevice};

const MAX_VERTEX_ATTRIBS: usize = 16;
const MAX_TEXTURE_UNITS: usize = 16;
const MAX_SURFACE_DIM: u32 = 4096;

#[allow(dead_code)]
pub mod gl {
    pub const DEPTH_BUFFER_BIT: u32 = 0x0000_0100;
    pub const STENCIL_BUFFER_BIT: u32 = 0x0000_0400;
    pub const COLOR_BUFFER_BIT: u32 = 0x0000_4000;

    pub const POINTS: u32 = 0x0000;
    pub const LINES: u32 = 0x0001;
    pub const LINE_LOOP: u32 = 0x0002;
    pub const LINE_STRIP: u32 = 0x0003;
    pub const TRIANGLES: u32 = 0x0004;
    pub const TRIANGLE_STRIP: u32 = 0x0005;
    pub const TRIANGLE_FAN: u32 = 0x0006;

    pub const ZERO: u32 = 0;
    pub const ONE: u32 = 1;
    pub const SRC_COLOR: u32 = 0x0300;
    pub const ONE_MINUS_SRC_COLOR: u32 = 0x0301;
    pub const SRC_ALPHA: u32 = 0x0302;
    pub const ONE_MINUS_SRC_ALPHA: u32 = 0x0303;
    pub const DST_ALPHA: u32 = 0x0304;
    pub const ONE_MINUS_DST_ALPHA: u32 = 0x0305;
    pub const DST_COLOR: u32 = 0x0306;
    pub const ONE_MINUS_DST_COLOR: u32 = 0x0307;
    pub const SRC_ALPHA_SATURATE: u32 = 0x0308;
    pub const CONSTANT_COLOR: u32 = 0x8001;
    pub const ONE_MINUS_CONSTANT_COLOR: u32 = 0x8002;
    pub const CONSTANT_ALPHA: u32 = 0x8003;
    pub const ONE_MINUS_CONSTANT_ALPHA: u32 = 0x8004;

    pub const FUNC_ADD: u32 = 0x8006;
    pub const MIN: u32 = 0x8007;
    pub const MAX: u32 = 0x8008;
    pub const FUNC_SUBTRACT: u32 = 0x800A;
    pub const FUNC_REVERSE_SUBTRACT: u32 = 0x800B;

    pub const ARRAY_BUFFER: u32 = 0x8892;
    pub const ELEMENT_ARRAY_BUFFER: u32 = 0x8893;
    pub const UNIFORM_BUFFER: u32 = 0x8A11;

    pub const STREAM_DRAW: u32 = 0x88E0;
    pub const STATIC_DRAW: u32 = 0x88E4;
    pub const DYNAMIC_DRAW: u32 = 0x88E8;

    pub const CULL_FACE: u32 = 0x0B44;
    pub const DEPTH_TEST: u32 = 0x0B71;
    pub const STENCIL_TEST: u32 = 0x0B90;
    pub const DITHER: u32 = 0x0BD0;
    pub const BLEND: u32 = 0x0BE2;
    pub const SCISSOR_TEST: u32 = 0x0C11;
    pub const POLYGON_OFFSET_FILL: u32 = 0x8037;

    pub const FRONT: u32 = 0x0404;
    pub const BACK: u32 = 0x0405;
    pub const FRONT_AND_BACK: u32 = 0x0408;
    pub const CW: u32 = 0x0900;
    pub const CCW: u32 = 0x0901;

    pub const NEVER: u32 = 0x0200;
    pub const LESS: u32 = 0x0201;
    pub const EQUAL: u32 = 0x0202;
    pub const LEQUAL: u32 = 0x0203;
    pub const GREATER: u32 = 0x0204;
    pub const NOTEQUAL: u32 = 0x0205;
    pub const GEQUAL: u32 = 0x0206;
    pub const ALWAYS: u32 = 0x0207;

    pub const NO_ERROR: u32 = 0;
    pub const INVALID_ENUM: u32 = 0x0500;
    pub const INVALID_VALUE: u32 = 0x0501;
    pub const INVALID_OPERATION: u32 = 0x0502;
    pub const OUT_OF_MEMORY: u32 = 0x0505;
    pub const INVALID_FRAMEBUFFER_OPERATION: u32 = 0x0506;

    pub const BYTE: u32 = 0x1400;
    pub const UNSIGNED_BYTE: u32 = 0x1401;
    pub const SHORT: u32 = 0x1402;
    pub const UNSIGNED_SHORT: u32 = 0x1403;
    pub const INT: u32 = 0x1404;
    pub const UNSIGNED_INT: u32 = 0x1405;
    pub const FLOAT: u32 = 0x1406;

    pub const DEPTH_COMPONENT: u32 = 0x1902;
    pub const RED: u32 = 0x1903;
    pub const ALPHA: u32 = 0x1906;
    pub const RGB: u32 = 0x1907;
    pub const RGBA: u32 = 0x1908;
    pub const LUMINANCE: u32 = 0x1909;
    pub const LUMINANCE_ALPHA: u32 = 0x190A;
    pub const RG: u32 = 0x8227;
    pub const RGB8: u32 = 0x8051;
    pub const RGBA8: u32 = 0x8058;

    pub const FRAGMENT_SHADER: u32 = 0x8B30;
    pub const VERTEX_SHADER: u32 = 0x8B31;
    pub const SHADER_TYPE: u32 = 0x8B4F;
    pub const DELETE_STATUS: u32 = 0x8B80;
    pub const COMPILE_STATUS: u32 = 0x8B81;
    pub const LINK_STATUS: u32 = 0x8B82;
    pub const VALIDATE_STATUS: u32 = 0x8B83;
    pub const ATTACHED_SHADERS: u32 = 0x8B85;
    pub const ACTIVE_UNIFORMS: u32 = 0x8B86;
    pub const ACTIVE_ATTRIBUTES: u32 = 0x8B89;

    pub const TEXTURE_2D: u32 = 0x0DE1;
    pub const TEXTURE_CUBE_MAP: u32 = 0x8513;
    pub const TEXTURE_MAG_FILTER: u32 = 0x2800;
    pub const TEXTURE_MIN_FILTER: u32 = 0x2801;
    pub const TEXTURE_WRAP_S: u32 = 0x2802;
    pub const TEXTURE_WRAP_T: u32 = 0x2803;

    pub const NEAREST: u32 = 0x2600;
    pub const LINEAR: u32 = 0x2601;
    pub const NEAREST_MIPMAP_NEAREST: u32 = 0x2700;
    pub const LINEAR_MIPMAP_NEAREST: u32 = 0x2701;
    pub const NEAREST_MIPMAP_LINEAR: u32 = 0x2702;
    pub const LINEAR_MIPMAP_LINEAR: u32 = 0x2703;
    pub const REPEAT: u32 = 0x2901;
    pub const CLAMP_TO_EDGE: u32 = 0x812F;
    pub const MIRRORED_REPEAT: u32 = 0x8370;

    pub const TEXTURE0: u32 = 0x84C0;
    pub const TEXTURE1: u32 = 0x84C1;
    pub const TEXTURE2: u32 = 0x84C2;
    pub const TEXTURE3: u32 = 0x84C3;

    pub const VENDOR: u32 = 0x1F00;
    pub const RENDERER: u32 = 0x1F01;
    pub const VERSION: u32 = 0x1F02;
    pub const SHADING_LANGUAGE_VERSION: u32 = 0x8B8C;

    pub const SUBPIXEL_BITS: u32 = 0x0D50;
    pub const RED_BITS: u32 = 0x0D52;
    pub const GREEN_BITS: u32 = 0x0D53;
    pub const BLUE_BITS: u32 = 0x0D54;
    pub const ALPHA_BITS: u32 = 0x0D55;
    pub const DEPTH_BITS: u32 = 0x0D56;
    pub const STENCIL_BITS: u32 = 0x0D57;

    pub const MAX_TEXTURE_SIZE: u32 = 0x0D33;
    pub const MAX_VIEWPORT_DIMS: u32 = 0x0D3A;
    pub const MAX_RENDERBUFFER_SIZE: u32 = 0x84E8;
    pub const MAX_CUBE_MAP_TEXTURE_SIZE: u32 = 0x851C;
    pub const MAX_VERTEX_ATTRIBS: u32 = 0x8869;
    pub const MAX_TEXTURE_IMAGE_UNITS: u32 = 0x8872;
    pub const MAX_VERTEX_TEXTURE_IMAGE_UNITS: u32 = 0x8B4C;
    pub const MAX_COMBINED_TEXTURE_IMAGE_UNITS: u32 = 0x8B4D;
    pub const MAX_VERTEX_UNIFORM_VECTORS: u32 = 0x8DFB;
    pub const MAX_VARYING_VECTORS: u32 = 0x8DFC;
    pub const MAX_FRAGMENT_UNIFORM_VECTORS: u32 = 0x8DFD;

    pub const UNPACK_ALIGNMENT: u32 = 0x0CF5;
    pub const UNPACK_FLIP_Y_WEBGL: u32 = 0x9240;
    pub const UNPACK_PREMULTIPLY_ALPHA_WEBGL: u32 = 0x9241;
}

// ============================================================================
// GLSL ES 1.00 / 3.00 -> HLSL SM 4.0 Transpiler
// ============================================================================

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GlslStage {
    Vertex,
    Fragment,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GlslType {
    Float,
    Int,
    UInt,
    Bool,
    Vec2,
    Vec3,
    Vec4,
    IVec2,
    IVec3,
    IVec4,
    UVec2,
    UVec3,
    UVec4,
    BVec2,
    BVec3,
    BVec4,
    Mat2,
    Mat3,
    Mat4,
    Sampler2D,
}

impl GlslType {
    fn from_glsl(s: &str) -> Option<Self> {
        match s {
            "float" => Some(Self::Float),
            "int" => Some(Self::Int),
            "uint" => Some(Self::UInt),
            "bool" => Some(Self::Bool),
            "vec2" => Some(Self::Vec2),
            "vec3" => Some(Self::Vec3),
            "vec4" => Some(Self::Vec4),
            "ivec2" => Some(Self::IVec2),
            "ivec3" => Some(Self::IVec3),
            "ivec4" => Some(Self::IVec4),
            "uvec2" => Some(Self::UVec2),
            "uvec3" => Some(Self::UVec3),
            "uvec4" => Some(Self::UVec4),
            "bvec2" => Some(Self::BVec2),
            "bvec3" => Some(Self::BVec3),
            "bvec4" => Some(Self::BVec4),
            "mat2" => Some(Self::Mat2),
            "mat3" => Some(Self::Mat3),
            "mat4" => Some(Self::Mat4),
            "sampler2D" => Some(Self::Sampler2D),
            _ => None,
        }
    }

    fn hlsl_type(self) -> &'static str {
        match self {
            Self::Float => "float",
            Self::Int => "int",
            Self::UInt => "uint",
            Self::Bool => "bool",
            Self::Vec2 => "float2",
            Self::Vec3 => "float3",
            Self::Vec4 => "float4",
            Self::IVec2 => "int2",
            Self::IVec3 => "int3",
            Self::IVec4 => "int4",
            Self::UVec2 => "uint2",
            Self::UVec3 => "uint3",
            Self::UVec4 => "uint4",
            Self::BVec2 => "bool2",
            Self::BVec3 => "bool3",
            Self::BVec4 => "bool4",
            Self::Mat2 => "float2x2",
            Self::Mat3 => "float3x3",
            Self::Mat4 => "float4x4",
            Self::Sampler2D => "Texture2D",
        }
    }

    fn hlsl_cbuffer_type(self) -> &'static str {
        match self {
            Self::Mat2 => "column_major float2x2",
            Self::Mat3 => "column_major float3x3",
            Self::Mat4 => "column_major float4x4",
            _ => self.hlsl_type(),
        }
    }

    fn cbuffer_regs(self) -> usize {
        match self {
            Self::Mat2 => 2,
            Self::Mat3 => 3,
            Self::Mat4 => 4,
            Self::Sampler2D => 0,
            _ => 1,
        }
    }

    fn default_dxgi_format(self) -> DXGI_FORMAT {
        match self {
            Self::Float => DXGI_FORMAT_R32_FLOAT,
            Self::Vec2 => DXGI_FORMAT_R32G32_FLOAT,
            Self::Vec3 => DXGI_FORMAT_R32G32B32_FLOAT,
            Self::Vec4 => DXGI_FORMAT_R32G32B32A32_FLOAT,
            Self::Int | Self::Bool => DXGI_FORMAT_R32_SINT,
            Self::IVec2 | Self::BVec2 => DXGI_FORMAT_R32G32_SINT,
            Self::IVec3 | Self::BVec3 => DXGI_FORMAT_R32G32B32_SINT,
            Self::IVec4 | Self::BVec4 => DXGI_FORMAT_R32G32B32A32_SINT,
            Self::UInt => DXGI_FORMAT_R32_UINT,
            Self::UVec2 => DXGI_FORMAT_R32G32_UINT,
            Self::UVec3 => DXGI_FORMAT_R32G32B32_UINT,
            Self::UVec4 => DXGI_FORMAT_R32G32B32A32_UINT,
            _ => DXGI_FORMAT_R32G32B32A32_FLOAT,
        }
    }
}

#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct AttribDesc {
    pub name: String,
    pub hlsl_name: String,
    pub location: u32,
    pub glsl_type: GlslType,
}

#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct VaryingDesc {
    pub name: String,
    pub hlsl_name: String,
    pub semantic_index: u32,
    pub glsl_type: GlslType,
    pub flat: bool,
}

#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct UniformDesc {
    pub name: String,
    pub hlsl_name: String,
    pub glsl_type: GlslType,
    pub byte_offset: usize,
    pub array_len: usize,
    pub sampler_slot: Option<u32>,
}

#[allow(dead_code)]
#[derive(Clone, Debug)]
pub struct TranspiledShader {
    pub hlsl: String,
    pub attribs: Vec<AttribDesc>,
    pub varyings: Vec<VaryingDesc>,
    pub uniforms: Vec<UniformDesc>,
    pub cbuffer_size: usize,
    pub is_es3: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TokKind {
    Ident,
    Number,
    Punct,
    Directive,
}

#[derive(Clone, Debug)]
struct Token {
    kind: TokKind,
    text: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ExprClass {
    Scalar,
    Vector,
    Matrix,
    Unknown,
}

impl ExprClass {
    fn from_glsl_type(t: GlslType) -> Self {
        match t {
            GlslType::Float | GlslType::Int | GlslType::UInt | GlslType::Bool => Self::Scalar,
            GlslType::Vec2
            | GlslType::Vec3
            | GlslType::Vec4
            | GlslType::IVec2
            | GlslType::IVec3
            | GlslType::IVec4
            | GlslType::UVec2
            | GlslType::UVec3
            | GlslType::UVec4
            | GlslType::BVec2
            | GlslType::BVec3
            | GlslType::BVec4 => Self::Vector,
            GlslType::Mat2 | GlslType::Mat3 | GlslType::Mat4 => Self::Matrix,
            GlslType::Sampler2D => Self::Unknown,
        }
    }
}

fn escape_hlsl_ident(name: &str) -> String {
    match name {
        "sample" | "point" | "line" | "linear" | "matrix" | "vector" | "half" | "fixed"
        | "snorm" | "unorm" | "nointerpolation" | "centroid" | "noperspective" | "groupshared"
        | "cbuffer" | "tbuffer" | "packoffset" | "register" | "texture" | "sampler" => {
            format!("_hlsl_{name}")
        }
        _ => name.to_string(),
    }
}

fn strip_glsl_comments(src: &str) -> String {
    let bytes = src.as_bytes();
    let mut out = String::with_capacity(src.len());
    let mut i = 0;
    while i < bytes.len() {
        if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'/' {
            i += 2;
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
        } else if i + 1 < bytes.len() && bytes[i] == b'/' && bytes[i + 1] == b'*' {
            i += 2;
            while i + 1 < bytes.len() && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                if bytes[i] == b'\n' {
                    out.push('\n');
                }
                i += 1;
            }
            if i + 1 < bytes.len() {
                i += 2;
            }
            out.push(' ');
        } else {
            let ch = src[i..].chars().next().unwrap();
            out.push(ch);
            i += ch.len_utf8();
        }
    }
    out
}

fn tokenize_glsl(src: &str) -> Vec<Token> {
    let clean = strip_glsl_comments(src);
    let bytes = clean.as_bytes();
    let mut tokens = Vec::new();
    let mut i = 0;
    let mut line_start = true;

    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\n' || b == b'\r' {
            line_start = true;
            i += 1;
            continue;
        }
        if b == b' ' || b == b'\t' {
            i += 1;
            continue;
        }
        if line_start && b == b'#' {
            let start = i;
            while i < bytes.len() && bytes[i] != b'\n' && bytes[i] != b'\r' {
                i += 1;
            }
            tokens.push(Token {
                kind: TokKind::Directive,
                text: clean[start..i].trim().to_string(),
            });
            line_start = false;
            continue;
        }
        line_start = false;

        if b.is_ascii_alphabetic() || b == b'_' {
            let start = i;
            while i < bytes.len() && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_') {
                i += 1;
            }
            tokens.push(Token {
                kind: TokKind::Ident,
                text: clean[start..i].to_string(),
            });
            continue;
        }

        if b.is_ascii_digit()
            || (b == b'.' && i + 1 < bytes.len() && bytes[i + 1].is_ascii_digit())
        {
            let start = i;
            if b == b'0' && i + 1 < bytes.len() && (bytes[i + 1] == b'x' || bytes[i + 1] == b'X') {
                i += 2;
                while i < bytes.len() && bytes[i].is_ascii_hexdigit() {
                    i += 1;
                }
            } else {
                while i < bytes.len() && bytes[i].is_ascii_digit() {
                    i += 1;
                }
                if i < bytes.len() && bytes[i] == b'.' {
                    i += 1;
                    while i < bytes.len() && bytes[i].is_ascii_digit() {
                        i += 1;
                    }
                }
                if i < bytes.len() && (bytes[i] == b'e' || bytes[i] == b'E') {
                    i += 1;
                    if i < bytes.len() && (bytes[i] == b'+' || bytes[i] == b'-') {
                        i += 1;
                    }
                    while i < bytes.len() && bytes[i].is_ascii_digit() {
                        i += 1;
                    }
                }
            }
            while i < bytes.len()
                && matches!(bytes[i], b'f' | b'F' | b'u' | b'U' | b'l' | b'L')
            {
                i += 1;
            }
            tokens.push(Token {
                kind: TokKind::Number,
                text: clean[start..i].to_string(),
            });
            continue;
        }

        if i + 1 < bytes.len() {
            let pair = &clean[i..i + 2];
            if matches!(
                pair,
                "==" | "!="
                    | "<="
                    | ">="
                    | "&&"
                    | "||"
                    | "++"
                    | "--"
                    | "+="
                    | "-="
                    | "*="
                    | "/="
                    | "%="
                    | "<<"
                    | ">>"
                    | "&="
                    | "|="
                    | "^="
            ) {
                tokens.push(Token {
                    kind: TokKind::Punct,
                    text: pair.to_string(),
                });
                i += 2;
                continue;
            }
        }

        let ch = clean[i..].chars().next().unwrap();
        tokens.push(Token {
            kind: TokKind::Punct,
            text: ch.to_string(),
        });
        i += ch.len_utf8();
    }

    tokens
}

fn find_matching_delim(tokens: &[Token], open_idx: usize, open: &str, close: &str) -> usize {
    let mut depth = 0i32;
    for (idx, tok) in tokens.iter().enumerate().skip(open_idx) {
        if tok.kind == TokKind::Punct {
            if tok.text == open {
                depth += 1;
            } else if tok.text == close {
                depth -= 1;
                if depth == 0 {
                    return idx;
                }
            }
        }
    }
    tokens.len().saturating_sub(1)
}

fn split_top_level_args<'a>(tokens: &'a [Token]) -> Vec<&'a [Token]> {
    if tokens.is_empty() {
        return Vec::new();
    }
    let mut args = Vec::new();
    let mut depth = 0i32;
    let mut start = 0usize;
    for (i, tok) in tokens.iter().enumerate() {
        if tok.kind == TokKind::Punct {
            match tok.text.as_str() {
                "(" | "[" | "{" => depth += 1,
                ")" | "]" | "}" => depth -= 1,
                "," if depth == 0 => {
                    args.push(&tokens[start..i]);
                    start = i + 1;
                }
                _ => {}
            }
        }
    }
    args.push(&tokens[start..]);
    args
}

struct ParsedHeader {
    is_es3: bool,
    attribs: Vec<AttribDesc>,
    varyings: Vec<VaryingDesc>,
    uniforms: Vec<UniformDesc>,
    cbuffer_size: usize,
    frag_out_name: Option<String>,
    frag_out_hlsl: Option<String>,
    directives: Vec<String>,
    body_chunks: Vec<Vec<Token>>,
    uses_vertex_id: bool,
    uses_frag_coord: bool,
    uses_frag_color: bool,
    uses_front_facing: bool,
}

fn is_precision_qualifier(s: &str) -> bool {
    matches!(s, "lowp" | "mediump" | "highp")
}

fn parse_layout_location(tokens: &[Token]) -> Option<u32> {
    let mut i = 0;
    while i + 2 < tokens.len() {
        if tokens[i].text == "location" && tokens[i + 1].text == "=" {
            if let Ok(n) = tokens[i + 2].text.parse::<u32>() {
                return Some(n);
            }
        }
        i += 1;
    }
    None
}

fn parse_glsl_top_level(
    src: &str,
    stage: GlslStage,
    varying_semantics: Option<&HashMap<String, u32>>,
) -> Result<ParsedHeader, String> {
    let tokens = tokenize_glsl(src);
    let mut is_es3 = false;
    let mut raw_attribs: Vec<(String, Option<u32>, GlslType)> = Vec::new();
    let mut raw_varyings: Vec<(String, GlslType, bool)> = Vec::new();
    let mut uniforms: Vec<UniformDesc> = Vec::new();
    let mut next_cb_reg: usize = 0;
    let mut next_sampler_slot: u32 = 0;
    let mut frag_out_name: Option<String> = None;
    let mut frag_out_hlsl: Option<String> = None;
    let mut directives = Vec::new();
    let mut body_chunks: Vec<Vec<Token>> = Vec::new();

    let mut uses_vertex_id = false;
    let mut uses_frag_coord = false;
    let mut uses_frag_color = false;
    let mut uses_front_facing = false;

    for tok in &tokens {
        if tok.kind == TokKind::Ident {
            match tok.text.as_str() {
                "gl_VertexID" => uses_vertex_id = true,
                "gl_FragCoord" => uses_frag_coord = true,
                "gl_FragColor" => uses_frag_color = true,
                "gl_FrontFacing" => uses_front_facing = true,
                _ => {}
            }
        }
    }

    let mut i = 0usize;
    while i < tokens.len() {
        if tokens[i].kind == TokKind::Directive {
            let line = &tokens[i].text;
            if line.starts_with("#version") {
                if line.contains("300") {
                    is_es3 = true;
                }
            } else if !line.starts_with("#extension") {
                directives.push(line.clone());
            }
            i += 1;
            continue;
        }

        if tokens[i].kind == TokKind::Ident && tokens[i].text == "precision" {
            while i < tokens.len() && tokens[i].text != ";" {
                i += 1;
            }
            if i < tokens.len() {
                i += 1;
            }
            continue;
        }

        let start = i;
        let mut layout_loc: Option<u32> = None;
        let mut storage: Option<&str> = None;
        let mut is_flat = false;
        let mut is_const = false;

        let mut scan = i;
        loop {
            if scan >= tokens.len() {
                break;
            }
            let t = tokens[scan].text.as_str();
            if t == "layout" && scan + 1 < tokens.len() && tokens[scan + 1].text == "(" {
                let close = find_matching_delim(&tokens, scan + 1, "(", ")");
                layout_loc = parse_layout_location(&tokens[scan + 2..close]);
                scan = close + 1;
            } else if matches!(t, "attribute" | "varying" | "in" | "out" | "uniform") {
                storage = Some(t);
                scan += 1;
            } else if t == "flat" {
                is_flat = true;
                scan += 1;
            } else if t == "const" {
                is_const = true;
                scan += 1;
            } else if is_precision_qualifier(t)
                || matches!(t, "invariant" | "smooth" | "centroid" | "noperspective")
            {
                scan += 1;
            } else {
                break;
            }
        }

        if let Some(qual) = storage {
            if scan >= tokens.len() {
                return Err("Unexpected end of shader after storage qualifier".into());
            }
            let ty_name = tokens[scan].text.as_str();
            let Some(glsl_ty) = GlslType::from_glsl(ty_name) else {
                return Err(format!("Unsupported GLSL interface type: {ty_name}"));
            };
            scan += 1;

            let mut semi = scan;
            while semi < tokens.len() && tokens[semi].text != ";" {
                semi += 1;
            }
            let decl_slice = &tokens[scan..semi];
            for item in split_top_level_args(decl_slice) {
                if item.is_empty() {
                    continue;
                }
                let name = item[0].text.clone();
                let mut array_len = 1usize;
                if item.len() >= 4 && item[1].text == "[" && item[3].text == "]" {
                    if let Ok(n) = item[2].text.parse::<usize>() {
                        array_len = n.max(1);
                    }
                }
                let hlsl_name = escape_hlsl_ident(&name);
                match (stage, qual) {
                    (GlslStage::Vertex, "attribute" | "in") => {
                        raw_attribs.push((name, layout_loc, glsl_ty));
                        layout_loc = layout_loc.map(|l| l + 1);
                    }
                    (GlslStage::Vertex, "varying" | "out")
                    | (GlslStage::Fragment, "varying" | "in") => {
                        raw_varyings.push((name, glsl_ty, is_flat));
                    }
                    (GlslStage::Fragment, "out") => {
                        frag_out_name = Some(name);
                        frag_out_hlsl = Some(hlsl_name);
                    }
                    (_, "uniform") => {
                        if glsl_ty == GlslType::Sampler2D {
                            uniforms.push(UniformDesc {
                                name,
                                hlsl_name,
                                glsl_type: glsl_ty,
                                byte_offset: 0,
                                array_len: 1,
                                sampler_slot: Some(next_sampler_slot),
                            });
                            next_sampler_slot += 1;
                        } else {
                            let regs = glsl_ty.cbuffer_regs() * array_len;
                            uniforms.push(UniformDesc {
                                name,
                                hlsl_name,
                                glsl_type: glsl_ty,
                                byte_offset: next_cb_reg * 16,
                                array_len,
                                sampler_slot: None,
                            });
                            next_cb_reg += regs;
                        }
                    }
                    _ => {}
                }
            }
            i = (semi + 1).min(tokens.len());
            continue;
        }

        // Non-interface top-level item: struct, function, or global variable/constant.
        let mut end = start;
        let mut found_brace = false;
        let mut is_struct = tokens[start].text == "struct";
        while end < tokens.len() {
            if tokens[end].kind == TokKind::Punct {
                if tokens[end].text == "{" {
                    let close = find_matching_delim(&tokens, end, "{", "}");
                    end = close + 1;
                    found_brace = true;
                    if is_struct && end < tokens.len() && tokens[end].text == ";" {
                        end += 1;
                    }
                    break;
                }
                if tokens[end].text == ";" {
                    end += 1;
                    break;
                }
            }
            if tokens[end].text == "struct" {
                is_struct = true;
            }
            end += 1;
        }

        let mut chunk = tokens[start..end].to_vec();
        // Prefix global variable/const declarations with `static` so they do not occupy cbuffer b0.
        let is_func_proto = !found_brace && chunk.iter().any(|t| t.text == "(");
        if !found_brace && !is_struct && !is_func_proto && !chunk.is_empty() {
            let already_static = chunk[0].text == "static";
            if !already_static && (is_const || GlslType::from_glsl(&chunk[0].text).is_some()) {
                chunk.insert(
                    0,
                    Token {
                        kind: TokKind::Ident,
                        text: "static".into(),
                    },
                );
            }
        }
        body_chunks.push(chunk);
        i = end;
    }

    // Assign attribute locations deterministically: honor explicit layout(location=N) first.
    let mut used_locs = [false; MAX_VERTEX_ATTRIBS];
    for &(_, loc, _) in &raw_attribs {
        if let Some(l) = loc {
            if (l as usize) < MAX_VERTEX_ATTRIBS {
                used_locs[l as usize] = true;
            }
        }
    }
    let mut attribs = Vec::with_capacity(raw_attribs.len());
    for (name, explicit_loc, glsl_type) in raw_attribs {
        let location = if let Some(l) = explicit_loc {
            l
        } else {
            let mut chosen = 0u32;
            while (chosen as usize) < MAX_VERTEX_ATTRIBS && used_locs[chosen as usize] {
                chosen += 1;
            }
            if (chosen as usize) < MAX_VERTEX_ATTRIBS {
                used_locs[chosen as usize] = true;
            }
            chosen
        };
        let hlsl_name = escape_hlsl_ident(&name);
        attribs.push(AttribDesc {
            name,
            hlsl_name,
            location,
            glsl_type,
        });
    }

    // Assign varying semantic indices deterministically (alphabetical unless explicit map supplied).
    let mut varyings = Vec::with_capacity(raw_varyings.len());
    if let Some(sem_map) = varying_semantics {
        let mut next_fallback = sem_map.values().copied().max().map_or(0, |m| m + 1);
        for (name, glsl_type, flat) in raw_varyings {
            let semantic_index = if let Some(&idx) = sem_map.get(&name) {
                idx
            } else {
                let idx = next_fallback;
                next_fallback += 1;
                idx
            };
            let hlsl_name = escape_hlsl_ident(&name);
            varyings.push(VaryingDesc {
                name,
                hlsl_name,
                semantic_index,
                glsl_type,
                flat,
            });
        }
    } else {
        let mut ordered: BTreeMap<String, (GlslType, bool)> = BTreeMap::new();
        for (name, glsl_type, flat) in raw_varyings {
            ordered.insert(name, (glsl_type, flat));
        }
        for (idx, (name, (glsl_type, flat))) in ordered.into_iter().enumerate() {
            let hlsl_name = escape_hlsl_ident(&name);
            varyings.push(VaryingDesc {
                name,
                hlsl_name,
                semantic_index: idx as u32,
                glsl_type,
                flat,
            });
        }
    }

    Ok(ParsedHeader {
        is_es3,
        attribs,
        varyings,
        uniforms,
        cbuffer_size: next_cb_reg * 16,
        frag_out_name,
        frag_out_hlsl,
        directives,
        body_chunks,
        uses_vertex_id,
        uses_frag_coord,
        uses_frag_color,
        uses_front_facing,
    })
}

struct Rewriter {
    stage: GlslStage,
    var_types: HashMap<String, ExprClass>,
    samplers: HashMap<String, String>,
    uses_mod: bool,
    uses_mk_mat2: bool,
    uses_mk_mat3: bool,
    uses_mk_mat4: bool,
}

impl Rewriter {
    fn new(stage: GlslStage, header: &ParsedHeader) -> Self {
        let mut var_types = HashMap::new();
        let mut samplers = HashMap::new();
        for a in &header.attribs {
            var_types.insert(a.name.clone(), ExprClass::from_glsl_type(a.glsl_type));
        }
        for v in &header.varyings {
            var_types.insert(v.name.clone(), ExprClass::from_glsl_type(v.glsl_type));
        }
        for u in &header.uniforms {
            var_types.insert(u.name.clone(), ExprClass::from_glsl_type(u.glsl_type));
            if u.glsl_type == GlslType::Sampler2D {
                samplers.insert(u.name.clone(), u.hlsl_name.clone());
            }
        }
        if let Some(ref fo) = header.frag_out_name {
            var_types.insert(fo.clone(), ExprClass::Vector);
        }
        var_types.insert("gl_Position".into(), ExprClass::Vector);
        var_types.insert("gl_FragColor".into(), ExprClass::Vector);
        var_types.insert("gl_FragCoord".into(), ExprClass::Vector);
        var_types.insert("gl_VertexID".into(), ExprClass::Scalar);
        var_types.insert("gl_FrontFacing".into(), ExprClass::Scalar);

        Self {
            stage,
            var_types,
            samplers,
            uses_mod: false,
            uses_mk_mat2: false,
            uses_mk_mat3: false,
            uses_mk_mat4: false,
        }
    }

    fn map_ident(&self, ident: &str) -> String {
        match ident {
            "gl_Position" => "_madify_gl_Position".into(),
            "gl_FragColor" => "_madify_gl_FragColor".into(),
            "gl_FragCoord" => "_madify_gl_FragCoord".into(),
            "gl_VertexID" => "_madify_gl_VertexID".into(),
            "gl_FrontFacing" => "_madify_gl_FrontFacing".into(),
            other => {
                if let Some(t) = GlslType::from_glsl(other) {
                    t.hlsl_type().into()
                } else {
                    escape_hlsl_ident(other)
                }
            }
        }
    }

    fn rewrite_top_chunk(&mut self, chunk: &[Token]) -> String {
        // Detect function definition `<ret> <name>(...) { ... }`.
        let mut out = String::new();
        let mut i = 0usize;
        let saved_types = self.var_types.clone();

        while i < chunk.len() {
            let tok = &chunk[i];
            if tok.kind == TokKind::Ident && is_precision_qualifier(&tok.text) {
                i += 1;
                continue;
            }
            // Function header check: `<ident> main (` or `<ident> <fn_name> (` at top level.
            if tok.kind == TokKind::Ident
                && i + 1 < chunk.len()
                && chunk[i + 1].kind == TokKind::Punct
                && chunk[i + 1].text == "("
                && i > 0
            {
                let fn_name = if tok.text == "main" {
                    "_madify_user_main".to_string()
                } else {
                    escape_hlsl_ident(&tok.text)
                };
                let close_paren = find_matching_delim(chunk, i + 1, "(", ")");
                if !out.is_empty() && !out.ends_with(' ') && !out.ends_with('\n') {
                    out.push(' ');
                }
                out.push_str(&fn_name);
                out.push('(');
                let params = &chunk[i + 2..close_paren];
                if !(params.len() == 1 && params[0].text == "void") {
                    let param_list = split_top_level_args(params);
                    for (pi, p) in param_list.iter().enumerate() {
                        if pi > 0 {
                            out.push_str(", ");
                        }
                        self.rewrite_param(p, &mut out);
                    }
                }
                out.push(')');
                i = close_paren + 1;
                if i < chunk.len() && chunk[i].text == "{" {
                    let close_brace = find_matching_delim(chunk, i, "{", "}");
                    out.push_str(" {\n");
                    self.rewrite_block(&chunk[i + 1..close_brace], &mut out);
                    out.push_str("}\n");
                    i = close_brace + 1;
                }
                continue;
            }
            if tok.text == "{" {
                let close = find_matching_delim(chunk, i, "{", "}");
                out.push_str(" {\n");
                self.rewrite_block(&chunk[i + 1..close], &mut out);
                out.push_str("}");
                i = close + 1;
                continue;
            }
            if tok.text == "=" {
                out.push_str(" = ");
                let mut semi = i + 1;
                while semi < chunk.len() && chunk[semi].text != ";" {
                    semi += 1;
                }
                let (expr_str, _) = self.rewrite_expr_range(&chunk[i + 1..semi]);
                out.push_str(&expr_str);
                i = semi;
                continue;
            }
            // Record global variable types.
            if let Some(gt) = GlslType::from_glsl(&tok.text) {
                if i + 1 < chunk.len() && chunk[i + 1].kind == TokKind::Ident {
                    self.var_types
                        .insert(chunk[i + 1].text.clone(), ExprClass::from_glsl_type(gt));
                }
            }
            if !out.is_empty()
                && !out.ends_with(' ')
                && !out.ends_with('\n')
                && !out.ends_with('(')
                && !matches!(tok.text.as_str(), ";" | "," | ")" | "]" | ".")
            {
                out.push(' ');
            }
            out.push_str(&self.map_ident(&tok.text));
            if tok.text == ";" {
                out.push('\n');
            }
            i += 1;
        }

        // Restore function-local param types while keeping any top-level globals.
        if chunk.iter().any(|t| t.text == "{") {
            self.var_types = saved_types;
        }
        out
    }

    fn rewrite_param(&mut self, param: &[Token], out: &mut String) {
        let mut last_type: Option<GlslType> = None;
        for (idx, tok) in param.iter().enumerate() {
            if is_precision_qualifier(&tok.text) {
                continue;
            }
            if idx > 0 && !out.ends_with(' ') && !out.ends_with('(') && !matches!(tok.text.as_str(), "[" | "]") {
                out.push(' ');
            }
            if let Some(gt) = GlslType::from_glsl(&tok.text) {
                last_type = Some(gt);
                out.push_str(gt.hlsl_type());
            } else {
                if tok.kind == TokKind::Ident {
                    if let Some(gt) = last_type {
                        self.var_types
                            .insert(tok.text.clone(), ExprClass::from_glsl_type(gt));
                    }
                }
                if matches!(tok.text.as_str(), "in" | "out" | "inout" | "const") {
                    out.push_str(&tok.text);
                } else {
                    out.push_str(&self.map_ident(&tok.text));
                }
            }
        }
    }

    fn rewrite_block(&mut self, tokens: &[Token], out: &mut String) {
        let saved = self.var_types.clone();
        let mut i = 0usize;
        while i < tokens.len() {
            let t = tokens[i].text.as_str();
            if tokens[i].kind == TokKind::Directive {
                out.push_str(&tokens[i].text);
                out.push('\n');
                i += 1;
                continue;
            }
            if t == "{" {
                let close = find_matching_delim(tokens, i, "{", "}");
                out.push_str("{\n");
                self.rewrite_block(&tokens[i + 1..close], out);
                out.push_str("}\n");
                i = close + 1;
                continue;
            }
            if matches!(t, "if" | "while" | "for" | "switch")
                && i + 1 < tokens.len()
                && tokens[i + 1].text == "("
            {
                let close = find_matching_delim(tokens, i + 1, "(", ")");
                out.push_str(t);
                out.push('(');
                if t == "for" {
                    let inner = &tokens[i + 2..close];
                    let mut seg_start = 0usize;
                    let mut seg_idx = 0usize;
                    for (k, tk) in inner.iter().enumerate() {
                        if tk.text == ";" {
                            if seg_idx > 0 {
                                out.push_str("; ");
                            }
                            self.rewrite_statement(&inner[seg_start..k], out, false);
                            seg_start = k + 1;
                            seg_idx += 1;
                        }
                    }
                    if seg_idx > 0 {
                        out.push_str("; ");
                    }
                    self.rewrite_statement(&inner[seg_start..], out, false);
                } else {
                    let (cond, _) = self.rewrite_expr_range(&tokens[i + 2..close]);
                    out.push_str(&cond);
                }
                out.push_str(") ");
                i = close + 1;
                continue;
            }
            if t == "else" {
                out.push_str("else ");
                i += 1;
                continue;
            }
            // Statement ending at `;`.
            let mut semi = i;
            let mut depth = 0i32;
            while semi < tokens.len() {
                if tokens[semi].kind == TokKind::Punct {
                    match tokens[semi].text.as_str() {
                        "(" | "[" | "{" => depth += 1,
                        ")" | "]" | "}" => depth -= 1,
                        ";" if depth == 0 => break,
                        _ => {}
                    }
                }
                semi += 1;
            }
            self.rewrite_statement(&tokens[i..semi], out, true);
            i = (semi + 1).min(tokens.len());
        }
        self.var_types = saved;
    }

    fn rewrite_statement(&mut self, stmt: &[Token], out: &mut String, add_semi: bool) {
        if stmt.is_empty() {
            if add_semi {
                out.push_str(";\n");
            }
            return;
        }
        // Skip leading precision/const qualifiers to inspect declarations.
        let mut idx = 0usize;
        let mut is_const = false;
        while idx < stmt.len() {
            if stmt[idx].text == "const" {
                is_const = true;
                idx += 1;
            } else if is_precision_qualifier(&stmt[idx].text) {
                idx += 1;
            } else {
                break;
            }
        }
        if idx < stmt.len() {
            if let Some(gt) = GlslType::from_glsl(&stmt[idx].text) {
                // Local variable declaration (not a constructor call `vec4(...)`).
                if idx + 1 < stmt.len() && stmt[idx + 1].kind == TokKind::Ident {
                    if is_const {
                        out.push_str("const ");
                    }
                    out.push_str(gt.hlsl_type());
                    out.push(' ');
                    let decl_items = split_top_level_args(&stmt[idx + 1..]);
                    for (di, item) in decl_items.iter().enumerate() {
                        if di > 0 {
                            out.push_str(", ");
                        }
                        if item.is_empty() {
                            continue;
                        }
                        let vname = &item[0].text;
                        self.var_types
                            .insert(vname.clone(), ExprClass::from_glsl_type(gt));
                        out.push_str(&escape_hlsl_ident(vname));
                        let mut k = 1usize;
                        if k < item.len() && item[k].text == "[" {
                            let close = find_matching_delim(item, k, "[", "]");
                            out.push('[');
                            let (sz, _) = self.rewrite_expr_range(&item[k + 1..close]);
                            out.push_str(&sz);
                            out.push(']');
                            k = close + 1;
                        }
                        if k < item.len() && item[k].text == "=" {
                            out.push_str(" = ");
                            let (rhs, _) = self.rewrite_expr_range(&item[k + 1..]);
                            out.push_str(&rhs);
                        }
                    }
                    if add_semi {
                        out.push_str(";\n");
                    }
                    return;
                }
            }
        }

        if stmt[0].text == "return" {
            out.push_str("return");
            if stmt.len() > 1 {
                out.push(' ');
                let (expr, _) = self.rewrite_expr_range(&stmt[1..]);
                out.push_str(&expr);
            }
            if add_semi {
                out.push_str(";\n");
            }
            return;
        }
        if matches!(stmt[0].text.as_str(), "discard" | "break" | "continue") && stmt.len() == 1 {
            out.push_str(&stmt[0].text);
            if add_semi {
                out.push_str(";\n");
            }
            return;
        }

        // Check top-level `*=` with matrix operand -> rewrite `lhs = mul(lhs, rhs)`.
        if let Some(op_pos) = find_top_level_punct(stmt, "*=") {
            let (lhs, lcls) = self.rewrite_expr_range(&stmt[..op_pos]);
            let (rhs, rcls) = self.rewrite_expr_range(&stmt[op_pos + 1..]);
            if needs_hlsl_mul(lcls, rcls) {
                out.push_str(&format!("{lhs} = mul({lhs}, {rhs})"));
            } else {
                out.push_str(&format!("{lhs} *= {rhs}"));
            }
            if add_semi {
                out.push_str(";\n");
            }
            return;
        }

        let (expr, _) = self.rewrite_expr_range(stmt);
        out.push_str(&expr);
        if add_semi {
            out.push_str(";\n");
        }
    }

    fn rewrite_expr_range(&mut self, tokens: &[Token]) -> (String, ExprClass) {
        if tokens.is_empty() {
            return (String::new(), ExprClass::Unknown);
        }
        // Split at low-precedence top-level operators so multiplicative chains stay cleanly grouped.
        let mut out = String::new();
        let mut i = 0usize;
        let mut last_class = ExprClass::Unknown;
        let mut term_count = 0usize;

        while i < tokens.len() {
            // Parse a multiplicative chain: unary (('*' | '/' | '%') unary)*
            let (mut acc_str, mut acc_cls, mut next_i) = self.parse_unary(tokens, i);
            while next_i < tokens.len()
                && tokens[next_i].kind == TokKind::Punct
                && matches!(tokens[next_i].text.as_str(), "*" | "/" | "%")
            {
                let op = tokens[next_i].text.as_str();
                let (rhs_str, rhs_cls, after_rhs) = self.parse_unary(tokens, next_i + 1);
                if op == "*" && needs_hlsl_mul(acc_cls, rhs_cls) {
                    acc_str = format!("mul({acc_str}, {rhs_str})");
                    acc_cls = mul_result_class(acc_cls, rhs_cls);
                } else {
                    acc_str = format!("{acc_str} {op} {rhs_str}");
                    acc_cls = combine_arith_class(acc_cls, rhs_cls);
                }
                next_i = after_rhs;
            }
            out.push_str(&acc_str);
            last_class = acc_cls;
            term_count += 1;
            i = next_i;

            if i < tokens.len() {
                let op_tok = &tokens[i];
                if op_tok.kind == TokKind::Punct {
                    if op_tok.text == "," {
                        out.push_str(", ");
                    } else if matches!(
                        op_tok.text.as_str(),
                        "+" | "-"
                            | "="
                            | "+="
                            | "-="
                            | "/="
                            | "=="
                            | "!="
                            | "<"
                            | ">"
                            | "<="
                            | ">="
                            | "&&"
                            | "||"
                            | "?"
                            | ":"
                            | "&"
                            | "|"
                            | "^"
                            | "<<"
                            | ">>"
                    ) {
                        out.push(' ');
                        out.push_str(&op_tok.text);
                        out.push(' ');
                    } else {
                        out.push_str(&op_tok.text);
                    }
                    i += 1;
                } else {
                    out.push(' ');
                    out.push_str(&self.map_ident(&op_tok.text));
                    i += 1;
                }
            }
        }

        if term_count > 1 {
            // Preserve vector/scalar when additive/ternary expressions combine same class.
            return (out, last_class);
        }
        (out, last_class)
    }

    fn parse_unary(&mut self, tokens: &[Token], mut i: usize) -> (String, ExprClass, usize) {
        let mut prefix = String::new();
        while i < tokens.len()
            && tokens[i].kind == TokKind::Punct
            && matches!(tokens[i].text.as_str(), "+" | "-" | "!" | "~" | "++" | "--")
        {
            prefix.push_str(&tokens[i].text);
            i += 1;
        }
        let (primary, cls, next_i) = self.parse_postfix(tokens, i);
        (format!("{prefix}{primary}"), cls, next_i)
    }

    fn parse_postfix(&mut self, tokens: &[Token], i: usize) -> (String, ExprClass, usize) {
        if i >= tokens.len() {
            return (String::new(), ExprClass::Unknown, i);
        }
        let (mut expr, mut cls, mut next_i) = self.parse_primary(tokens, i);
        while next_i < tokens.len() && tokens[next_i].kind == TokKind::Punct {
            match tokens[next_i].text.as_str() {
                "." if next_i + 1 < tokens.len() => {
                    let field = &tokens[next_i + 1].text;
                    expr.push('.');
                    expr.push_str(&escape_hlsl_ident(field));
                    if is_swizzle(field) {
                        cls = if field.len() == 1 {
                            ExprClass::Scalar
                        } else {
                            ExprClass::Vector
                        };
                    }
                    next_i += 2;
                }
                "[" => {
                    let close = find_matching_delim(tokens, next_i, "[", "]");
                    let (idx_expr, _) = self.rewrite_expr_range(&tokens[next_i + 1..close]);
                    expr.push('[');
                    expr.push_str(&idx_expr);
                    expr.push(']');
                    cls = match cls {
                        ExprClass::Matrix => ExprClass::Vector,
                        ExprClass::Vector => ExprClass::Scalar,
                        other => other,
                    };
                    next_i = close + 1;
                }
                "++" | "--" => {
                    expr.push_str(&tokens[next_i].text);
                    next_i += 1;
                }
                _ => break,
            }
        }
        (expr, cls, next_i)
    }

    fn parse_primary(&mut self, tokens: &[Token], i: usize) -> (String, ExprClass, usize) {
        let tok = &tokens[i];
        if tok.kind == TokKind::Number {
            return (tok.text.clone(), ExprClass::Scalar, i + 1);
        }
        if tok.kind == TokKind::Punct && tok.text == "(" {
            let close = find_matching_delim(tokens, i, "(", ")");
            let (inner, cls) = self.rewrite_expr_range(&tokens[i + 1..close]);
            return (format!("({inner})"), cls, close + 1);
        }
        if tok.kind == TokKind::Ident {
            if tok.text == "true" || tok.text == "false" {
                return (tok.text.clone(), ExprClass::Scalar, i + 1);
            }
            // Function or type constructor call: `name(...)`.
            if i + 1 < tokens.len() && tokens[i + 1].kind == TokKind::Punct && tokens[i + 1].text == "(" {
                let close = find_matching_delim(tokens, i + 1, "(", ")");
                let raw_args = split_top_level_args(&tokens[i + 2..close]);
                let (call_str, cls) = self.rewrite_call(&tok.text, &raw_args);
                return (call_str, cls, close + 1);
            }
            let cls = self
                .var_types
                .get(&tok.text)
                .copied()
                .unwrap_or(ExprClass::Unknown);
            return (self.map_ident(&tok.text), cls, i + 1);
        }
        (tok.text.clone(), ExprClass::Unknown, i + 1)
    }

    fn rewrite_call(&mut self, name: &str, raw_args: &[&[Token]]) -> (String, ExprClass) {
        let mut arg_strs = Vec::with_capacity(raw_args.len());
        let mut arg_classes = Vec::with_capacity(raw_args.len());
        for arg in raw_args {
            let (s, c) = self.rewrite_expr_range(arg);
            arg_strs.push(s);
            arg_classes.push(c);
        }

        // Texture sampling intrinsics.
        if matches!(name, "texture2D" | "texture" | "texture2DLod" | "textureLod")
            && raw_args.len() >= 2
            && !raw_args[0].is_empty()
        {
            let samp_raw = &raw_args[0][0].text;
            let samp = self
                .samplers
                .get(samp_raw)
                .cloned()
                .unwrap_or_else(|| escape_hlsl_ident(samp_raw));
            let uv = &arg_strs[1];
            let call = if matches!(name, "texture2DLod" | "textureLod") && arg_strs.len() >= 3 {
                format!("{samp}.SampleLevel({samp}_samp, {uv}, {})", arg_strs[2])
            } else if self.stage == GlslStage::Vertex {
                format!("{samp}.SampleLevel({samp}_samp, {uv}, 0.0)")
            } else if arg_strs.len() >= 3 {
                format!("{samp}.SampleBias({samp}_samp, {uv}, {})", arg_strs[2])
            } else {
                format!("{samp}.Sample({samp}_samp, {uv})")
            };
            return (call, ExprClass::Vector);
        }

        if name == "texelFetch" && raw_args.len() >= 3 && !raw_args[0].is_empty() {
            let samp_raw = &raw_args[0][0].text;
            let samp = self
                .samplers
                .get(samp_raw)
                .cloned()
                .unwrap_or_else(|| escape_hlsl_ident(samp_raw));
            return (
                format!("{samp}.Load(int3({}, {}))", arg_strs[1], arg_strs[2]),
                ExprClass::Vector,
            );
        }

        // Vector/scalar type constructors.
        if let Some(gt) = GlslType::from_glsl(name) {
            let cls = ExprClass::from_glsl_type(gt);
            let joined = arg_strs.join(", ");
            let hlsl_ty = gt.hlsl_type();
            let expr = match gt {
                GlslType::Mat2 => {
                    if arg_strs.len() == 1 {
                        self.uses_mk_mat2 = true;
                        format!("_mk_mat2({joined})")
                    } else {
                        format!("transpose(float2x2({joined}))")
                    }
                }
                GlslType::Mat3 => {
                    if arg_strs.len() == 1 {
                        self.uses_mk_mat3 = true;
                        format!("_mk_mat3({joined})")
                    } else {
                        format!("transpose(float3x3({joined}))")
                    }
                }
                GlslType::Mat4 => {
                    if arg_strs.len() == 1 {
                        self.uses_mk_mat4 = true;
                        format!("_mk_mat4({joined})")
                    } else {
                        format!("transpose(float4x4({joined}))")
                    }
                }
                GlslType::Float | GlslType::Int | GlslType::UInt | GlslType::Bool => {
                    format!("(({hlsl_ty})({joined}))")
                }
                _ if arg_strs.len() == 1 => format!("(({hlsl_ty})({joined}))"),
                _ => format!("{hlsl_ty}({joined})"),
            };
            return (expr, cls);
        }

        // Standard GLSL built-in math functions.
        let joined = arg_strs.join(", ");
        let first_cls = arg_classes.first().copied().unwrap_or(ExprClass::Scalar);
        match name {
            "mix" => (format!("lerp({joined})"), first_cls),
            "fract" => (format!("frac({joined})"), first_cls),
            "inversesqrt" => (format!("rsqrt({joined})"), first_cls),
            "dFdx" => (format!("ddx({joined})"), first_cls),
            "dFdy" => (format!("ddy({joined})"), first_cls),
            "mod" => {
                self.uses_mod = true;
                (format!("_glsl_mod({joined})"), first_cls)
            }
            "atan" if arg_strs.len() == 2 => (format!("atan2({joined})"), first_cls),
            "dot" | "length" | "distance" => (format!("{name}({joined})"), ExprClass::Scalar),
            "cross" | "normalize" | "reflect" | "refract" => {
                (format!("{name}({joined})"), ExprClass::Vector)
            }
            "transpose" => (format!("transpose({joined})"), first_cls),
            _ => {
                let mapped = escape_hlsl_ident(name);
                let out_cls = if matches!(
                    name,
                    "sin"
                        | "cos"
                        | "tan"
                        | "asin"
                        | "acos"
                        | "atan"
                        | "pow"
                        | "exp"
                        | "log"
                        | "exp2"
                        | "log2"
                        | "sqrt"
                        | "abs"
                        | "sign"
                        | "floor"
                        | "ceil"
                        | "min"
                        | "max"
                        | "clamp"
                        | "step"
                        | "smoothstep"
                ) {
                    first_cls
                } else {
                    ExprClass::Unknown
                };
                (format!("{mapped}({joined})"), out_cls)
            }
        }
    }
}

fn find_top_level_punct(tokens: &[Token], target: &str) -> Option<usize> {
    let mut depth = 0i32;
    for (idx, tok) in tokens.iter().enumerate() {
        if tok.kind == TokKind::Punct {
            match tok.text.as_str() {
                "(" | "[" | "{" => depth += 1,
                ")" | "]" | "}" => depth -= 1,
                s if s == target && depth == 0 => return Some(idx),
                _ => {}
            }
        }
    }
    None
}

fn is_swizzle(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 4
        && (s.bytes().all(|b| matches!(b, b'x' | b'y' | b'z' | b'w'))
            || s.bytes().all(|b| matches!(b, b'r' | b'g' | b'b' | b'a'))
            || s.bytes().all(|b| matches!(b, b's' | b't' | b'p' | b'q')))
}

fn needs_hlsl_mul(lhs: ExprClass, rhs: ExprClass) -> bool {
    (lhs == ExprClass::Matrix && rhs != ExprClass::Scalar)
        || (rhs == ExprClass::Matrix && lhs != ExprClass::Scalar)
}

fn mul_result_class(lhs: ExprClass, rhs: ExprClass) -> ExprClass {
    match (lhs, rhs) {
        (ExprClass::Matrix, ExprClass::Matrix) => ExprClass::Matrix,
        (ExprClass::Matrix, ExprClass::Vector) | (ExprClass::Vector, ExprClass::Matrix) => {
            ExprClass::Vector
        }
        (ExprClass::Matrix, ExprClass::Unknown) | (ExprClass::Unknown, ExprClass::Matrix) => {
            ExprClass::Vector
        }
        _ => ExprClass::Unknown,
    }
}

fn combine_arith_class(lhs: ExprClass, rhs: ExprClass) -> ExprClass {
    if lhs == ExprClass::Matrix || rhs == ExprClass::Matrix {
        ExprClass::Matrix
    } else if lhs == ExprClass::Vector || rhs == ExprClass::Vector {
        ExprClass::Vector
    } else if lhs == ExprClass::Scalar && rhs == ExprClass::Scalar {
        ExprClass::Scalar
    } else {
        ExprClass::Unknown
    }
}

pub fn transpile_glsl_to_hlsl(
    glsl_src: &str,
    stage: GlslStage,
    varying_semantics: Option<&HashMap<String, u32>>,
) -> Result<TranspiledShader, String> {
    let header = parse_glsl_top_level(glsl_src, stage, varying_semantics)?;
    let mut rewriter = Rewriter::new(stage, &header);

    let mut user_code = String::new();
    for chunk in &header.body_chunks {
        user_code.push_str(&rewriter.rewrite_top_chunk(chunk));
    }

    let mut hlsl = String::with_capacity(user_code.len() + 1024);

    for dir in &header.directives {
        hlsl.push_str(dir);
        hlsl.push('\n');
    }

    if rewriter.uses_mod {
        hlsl.push_str(
            "float _glsl_mod(float x, float y) { return x - y * floor(x / y); }\n\
             float2 _glsl_mod(float2 x, float2 y) { return x - y * floor(x / y); }\n\
             float2 _glsl_mod(float2 x, float y) { return x - y * floor(x / y); }\n\
             float3 _glsl_mod(float3 x, float3 y) { return x - y * floor(x / y); }\n\
             float3 _glsl_mod(float3 x, float y) { return x - y * floor(x / y); }\n\
             float4 _glsl_mod(float4 x, float4 y) { return x - y * floor(x / y); }\n\
             float4 _glsl_mod(float4 x, float y) { return x - y * floor(x / y); }\n",
        );
    }
    if rewriter.uses_mk_mat2 {
        hlsl.push_str(
            "float2x2 _mk_mat2(float s) { return float2x2(s, 0.0, 0.0, s); }\n\
             float2x2 _mk_mat2(float3x3 m) { return (float2x2)m; }\n\
             float2x2 _mk_mat2(float4x4 m) { return (float2x2)m; }\n\
             float2x2 _mk_mat2(float2x2 m) { return m; }\n",
        );
    }
    if rewriter.uses_mk_mat3 {
        hlsl.push_str(
            "float3x3 _mk_mat3(float s) { return float3x3(s,0,0, 0,s,0, 0,0,s); }\n\
             float3x3 _mk_mat3(float4x4 m) { return (float3x3)m; }\n\
             float3x3 _mk_mat3(float3x3 m) { return m; }\n",
        );
    }
    if rewriter.uses_mk_mat4 {
        hlsl.push_str(
            "float4x4 _mk_mat4(float s) { return float4x4(s,0,0,0, 0,s,0,0, 0,0,s,0, 0,0,0,s); }\n\
             float4x4 _mk_mat4(float4x4 m) { return m; }\n",
        );
    }

    if header.cbuffer_size > 0 {
        hlsl.push_str("cbuffer _MadifyUniforms : register(b0) {\n");
        for u in &header.uniforms {
            if u.sampler_slot.is_some() {
                continue;
            }
            let reg = u.byte_offset / 16;
            if u.array_len > 1 {
                hlsl.push_str(&format!(
                    "    {} {}[{}] : packoffset(c{});\n",
                    u.glsl_type.hlsl_cbuffer_type(),
                    u.hlsl_name,
                    u.array_len,
                    reg
                ));
            } else {
                hlsl.push_str(&format!(
                    "    {} {} : packoffset(c{});\n",
                    u.glsl_type.hlsl_cbuffer_type(),
                    u.hlsl_name,
                    reg
                ));
            }
        }
        hlsl.push_str("};\n\n");
    }

    for u in &header.uniforms {
        if let Some(slot) = u.sampler_slot {
            hlsl.push_str(&format!(
                "Texture2D {} : register(t{});\nSamplerState {}_samp : register(s{});\n",
                u.hlsl_name, slot, u.hlsl_name, slot
            ));
        }
    }

    if stage == GlslStage::Vertex {
        hlsl.push_str("struct VSInput {\n");
        if header.attribs.is_empty() && !header.uses_vertex_id {
            hlsl.push_str("    uint _madify_vid : SV_VertexID;\n");
        } else {
            for a in &header.attribs {
                hlsl.push_str(&format!(
                    "    {} {} : TEXCOORD{};\n",
                    a.glsl_type.hlsl_type(),
                    a.hlsl_name,
                    a.location
                ));
            }
            if header.uses_vertex_id {
                hlsl.push_str("    uint _madify_vid : SV_VertexID;\n");
            }
        }
        hlsl.push_str("};\n\n");
    }

    hlsl.push_str("struct PSInput {\n");
    hlsl.push_str("    float4 _madify_pos : SV_POSITION;\n");
    for v in &header.varyings {
        let interp = if v.flat { "nointerpolation " } else { "" };
        hlsl.push_str(&format!(
            "    {}{} {} : TEXCOORD{};\n",
            interp,
            v.glsl_type.hlsl_type(),
            v.hlsl_name,
            v.semantic_index
        ));
    }
    hlsl.push_str("};\n\n");

    match stage {
        GlslStage::Vertex => {
            for a in &header.attribs {
                hlsl.push_str(&format!(
                    "static {} {};\n",
                    a.glsl_type.hlsl_type(),
                    a.hlsl_name
                ));
            }
            for v in &header.varyings {
                hlsl.push_str(&format!(
                    "static {} {};\n",
                    v.glsl_type.hlsl_type(),
                    v.hlsl_name
                ));
            }
            hlsl.push_str("static float4 _madify_gl_Position;\n");
            if header.uses_vertex_id {
                hlsl.push_str("static int _madify_gl_VertexID;\n");
            }
            hlsl.push('\n');
            hlsl.push_str(&user_code);
            hlsl.push_str("\nPSInput main(VSInput _in) {\n");
            for a in &header.attribs {
                hlsl.push_str(&format!("    {} = _in.{};\n", a.hlsl_name, a.hlsl_name));
            }
            for v in &header.varyings {
                hlsl.push_str(&format!(
                    "    {} = ({})0;\n",
                    v.hlsl_name,
                    v.glsl_type.hlsl_type()
                ));
            }
            if header.uses_vertex_id {
                hlsl.push_str("    _madify_gl_VertexID = (int)_in._madify_vid;\n");
            }
            hlsl.push_str("    _madify_gl_Position = float4(0.0, 0.0, 0.0, 1.0);\n");
            hlsl.push_str("    _madify_user_main();\n");
            hlsl.push_str("    PSInput _out = (PSInput)0;\n");
            hlsl.push_str("    _out._madify_pos = _madify_gl_Position;\n");
            // Map OpenGL clip-space Z [-w, +w] to D3D11 clip-space Z [0, +w].
            hlsl.push_str(
                "    _out._madify_pos.z = _out._madify_pos.z * 0.5 + _out._madify_pos.w * 0.5;\n",
            );
            for v in &header.varyings {
                hlsl.push_str(&format!("    _out.{} = {};\n", v.hlsl_name, v.hlsl_name));
            }
            hlsl.push_str("    return _out;\n");
            hlsl.push_str("}\n");
        }
        GlslStage::Fragment => {
            for v in &header.varyings {
                hlsl.push_str(&format!(
                    "static {} {};\n",
                    v.glsl_type.hlsl_type(),
                    v.hlsl_name
                ));
            }
            if header.uses_frag_coord {
                hlsl.push_str("static float4 _madify_gl_FragCoord;\n");
            }
            if header.uses_front_facing {
                hlsl.push_str("static bool _madify_gl_FrontFacing;\n");
            }
            let out_var = if let Some(ref custom) = header.frag_out_hlsl {
                hlsl.push_str(&format!("static float4 {custom};\n"));
                custom.as_str()
            } else {
                hlsl.push_str("static float4 _madify_gl_FragColor;\n");
                "_madify_gl_FragColor"
            };
            if header.frag_out_hlsl.is_some() && header.uses_frag_color {
                hlsl.push_str("static float4 _madify_gl_FragColor;\n");
            }
            hlsl.push('\n');
            hlsl.push_str(&user_code);
            if header.uses_front_facing {
                hlsl.push_str(
                    "\nfloat4 main(PSInput _in, bool _madify_ff : SV_IsFrontFace) : SV_TARGET {\n",
                );
            } else {
                hlsl.push_str("\nfloat4 main(PSInput _in) : SV_TARGET {\n");
            }
            for v in &header.varyings {
                hlsl.push_str(&format!("    {} = _in.{};\n", v.hlsl_name, v.hlsl_name));
            }
            if header.uses_frag_coord {
                hlsl.push_str("    _madify_gl_FragCoord = _in._madify_pos;\n");
            }
            if header.uses_front_facing {
                hlsl.push_str("    _madify_gl_FrontFacing = _madify_ff;\n");
            }
            hlsl.push_str(&format!("    {out_var} = float4(0.0, 0.0, 0.0, 1.0);\n"));
            hlsl.push_str("    _madify_user_main();\n");
            hlsl.push_str(&format!("    return {out_var};\n"));
            hlsl.push_str("}\n");
        }
    }

    Ok(TranspiledShader {
        hlsl,
        attribs: header.attribs,
        varyings: header.varyings,
        uniforms: header.uniforms,
        cbuffer_size: header.cbuffer_size,
        is_es3: header.is_es3,
    })
}

fn compile_hlsl_d3d(hlsl: &str, stage: GlslStage) -> Result<Vec<u8>, String> {
    let target = match stage {
        GlslStage::Vertex => b"vs_4_0\0".as_slice(),
        GlslStage::Fragment => b"ps_4_0\0".as_slice(),
    };
    let source_name = match stage {
        GlslStage::Vertex => b"webgl_vs.hlsl\0".as_slice(),
        GlslStage::Fragment => b"webgl_ps.hlsl\0".as_slice(),
    };
    let mut code: Option<ID3DBlob> = None;
    let mut errs: Option<ID3DBlob> = None;
    let hr = unsafe {
        D3DCompile(
            hlsl.as_ptr() as *const c_void,
            hlsl.len(),
            PCSTR(source_name.as_ptr()),
            None,
            None::<&ID3DInclude>,
            PCSTR(b"main\0".as_ptr()),
            PCSTR(target.as_ptr()),
            D3DCOMPILE_OPTIMIZATION_LEVEL1,
            0,
            &mut code,
            Some(&mut errs),
        )
    };
    if let Err(err) = hr {
        let diag = errs
            .as_ref()
            .map(blob_to_string)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| format!("D3DCompile failed: {err}"));
        return Err(diag);
    }
    let blob = code.ok_or_else(|| "D3DCompile returned empty bytecode blob".to_string())?;
    let bytes = unsafe {
        let ptr = blob.GetBufferPointer() as *const u8;
        let len = blob.GetBufferSize();
        std::slice::from_raw_parts(ptr, len).to_vec()
    };
    Ok(bytes)
}

fn blob_to_string(blob: &ID3DBlob) -> String {
    unsafe {
        let ptr = blob.GetBufferPointer() as *const u8;
        let len = blob.GetBufferSize();
        if ptr.is_null() || len == 0 {
            return String::new();
        }
        let slice = std::slice::from_raw_parts(ptr, len);
        let trimmed = match slice.iter().position(|&b| b == 0) {
            Some(pos) => &slice[..pos],
            None => slice,
        };
        String::from_utf8_lossy(trimmed).into_owned()
    }
}

// ============================================================================
// Direct3D 11 Device & Render Target Management
// ============================================================================

fn acquire_d3d11_device() -> Result<ID3D11Device, String> {
    if let Some(dev) = shared_d3d11_device() {
        return Ok(dev);
    }
    let attempts = [
        (D3D_DRIVER_TYPE_HARDWARE, D3D11_CREATE_DEVICE_BGRA_SUPPORT),
        (D3D_DRIVER_TYPE_WARP, D3D11_CREATE_DEVICE_BGRA_SUPPORT),
    ];
    for (driver, flags) in attempts {
        let mut device: Option<ID3D11Device> = None;
        let hr = unsafe {
            D3D11CreateDevice(
                None::<&IDXGIAdapter>,
                driver,
                HMODULE::default(),
                flags,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                None,
            )
        };
        if hr.is_ok() {
            if let Some(dev) = device {
                if let Ok(mt) = dev.cast::<ID3D11Multithread>() {
                    let _ = unsafe { mt.SetMultithreadProtected(true) };
                }
                return Ok(dev);
            }
        }
    }
    Err("Failed to create Direct3D 11 hardware or WARP device".into())
}

fn query_adapter_name(device: &ID3D11Device) -> String {
    let Ok(dxgi_dev) = device.cast::<IDXGIDevice>() else {
        return "Direct3D 11 Adapter".into();
    };
    let Ok(adapter) = (unsafe { dxgi_dev.GetAdapter() }) else {
        return "Direct3D 11 Adapter".into();
    };
    let Ok(desc) = (unsafe { adapter.GetDesc() }) else {
        return "Direct3D 11 Adapter".into();
    };
    let end = desc
        .Description
        .iter()
        .position(|&c| c == 0)
        .unwrap_or(desc.Description.len());
    let name = String::from_utf16_lossy(&desc.Description[..end]);
    if name.is_empty() {
        "Direct3D 11 Adapter".into()
    } else {
        name
    }
}

struct OffscreenTargets {
    color_tex: ID3D11Texture2D,
    rtv: ID3D11RenderTargetView,
    _depth_tex: ID3D11Texture2D,
    dsv: ID3D11DepthStencilView,
    staging_tex: ID3D11Texture2D,
}

impl OffscreenTargets {
    fn create(device: &ID3D11Device, width: u32, height: u32) -> Result<Self, String> {
        let color_desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_RENDER_TARGET.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let mut color_tex: Option<ID3D11Texture2D> = None;
        unsafe { device.CreateTexture2D(&color_desc, None, Some(&mut color_tex)) }
            .map_err(|e| format!("CreateTexture2D(color) failed: {e}"))?;
        let color_tex = color_tex.ok_or_else(|| "CreateTexture2D(color) returned null".to_string())?;

        let mut rtv: Option<ID3D11RenderTargetView> = None;
        unsafe { device.CreateRenderTargetView(&color_tex, None, Some(&mut rtv)) }
            .map_err(|e| format!("CreateRenderTargetView failed: {e}"))?;
        let rtv = rtv.ok_or_else(|| "CreateRenderTargetView returned null".to_string())?;

        let depth_desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_D24_UNORM_S8_UINT,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_DEPTH_STENCIL.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let mut depth_tex: Option<ID3D11Texture2D> = None;
        unsafe { device.CreateTexture2D(&depth_desc, None, Some(&mut depth_tex)) }
            .map_err(|e| format!("CreateTexture2D(depth) failed: {e}"))?;
        let depth_tex = depth_tex.ok_or_else(|| "CreateTexture2D(depth) returned null".to_string())?;

        let mut dsv: Option<ID3D11DepthStencilView> = None;
        unsafe { device.CreateDepthStencilView(&depth_tex, None, Some(&mut dsv)) }
            .map_err(|e| format!("CreateDepthStencilView failed: {e}"))?;
        let dsv = dsv.ok_or_else(|| "CreateDepthStencilView returned null".to_string())?;

        let staging_desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_STAGING,
            BindFlags: 0,
            CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
            MiscFlags: 0,
        };
        let mut staging_tex: Option<ID3D11Texture2D> = None;
        unsafe { device.CreateTexture2D(&staging_desc, None, Some(&mut staging_tex)) }
            .map_err(|e| format!("CreateTexture2D(staging) failed: {e}"))?;
        let staging_tex =
            staging_tex.ok_or_else(|| "CreateTexture2D(staging) returned null".to_string())?;

        Ok(Self {
            color_tex,
            rtv,
            _depth_tex: depth_tex,
            dsv,
            staging_tex,
        })
    }
}

fn create_d3d_buffer(
    device: &ID3D11Device,
    byte_width: u32,
    bind_flags: u32,
    initial: Option<&[u8]>,
) -> Result<ID3D11Buffer, String> {
    let desc = D3D11_BUFFER_DESC {
        ByteWidth: byte_width.max(4),
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: bind_flags,
        CPUAccessFlags: 0,
        MiscFlags: 0,
        StructureByteStride: 0,
    };
    let sub;
    let init_ptr = if let Some(bytes) = initial {
        sub = D3D11_SUBRESOURCE_DATA {
            pSysMem: bytes.as_ptr() as *const c_void,
            SysMemPitch: 0,
            SysMemSlicePitch: 0,
        };
        Some(&sub as *const D3D11_SUBRESOURCE_DATA)
    } else {
        None
    };
    let mut buf: Option<ID3D11Buffer> = None;
    unsafe { device.CreateBuffer(&desc, init_ptr, Some(&mut buf)) }
        .map_err(|e| format!("CreateBuffer failed: {e}"))?;
    buf.ok_or_else(|| "CreateBuffer returned null".to_string())
}

fn create_fallback_texture(
    device: &ID3D11Device,
) -> Result<(ID3D11Texture2D, ID3D11ShaderResourceView), String> {
    let black: [u8; 4] = [0, 0, 0, 255];
    let desc = D3D11_TEXTURE2D_DESC {
        Width: 1,
        Height: 1,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_R8G8B8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };
    let init = D3D11_SUBRESOURCE_DATA {
        pSysMem: black.as_ptr() as *const c_void,
        SysMemPitch: 4,
        SysMemSlicePitch: 0,
    };
    let mut tex: Option<ID3D11Texture2D> = None;
    unsafe { device.CreateTexture2D(&desc, Some(&init), Some(&mut tex)) }
        .map_err(|e| format!("CreateTexture2D(fallback) failed: {e}"))?;
    let tex = tex.ok_or_else(|| "CreateTexture2D(fallback) returned null".to_string())?;
    let mut srv: Option<ID3D11ShaderResourceView> = None;
    unsafe { device.CreateShaderResourceView(&tex, None, Some(&mut srv)) }
        .map_err(|e| format!("CreateShaderResourceView(fallback) failed: {e}"))?;
    let srv = srv.ok_or_else(|| "CreateShaderResourceView(fallback) returned null".to_string())?;
    Ok((tex, srv))
}

// ============================================================================
// WebGL State & Resource Tables
// ============================================================================

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
struct BlendKey {
    enabled: bool,
    src_rgb: u32,
    dst_rgb: u32,
    src_alpha: u32,
    dst_alpha: u32,
    eq_rgb: u32,
    eq_alpha: u32,
    write_mask: u8,
}

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
struct DepthStencilKey {
    depth_test: bool,
    depth_write: bool,
    depth_func: u32,
}

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
struct RasterizerKey {
    cull_enabled: bool,
    cull_mode: u32,
    front_face: u32,
    scissor_enabled: bool,
}

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq)]
struct SamplerKey {
    min_filter: u32,
    mag_filter: u32,
    wrap_s: u32,
    wrap_t: u32,
}

struct GlBuffer {
    data: Vec<u8>,
    gpu: Option<ID3D11Buffer>,
    gpu_capacity: u32,
}

#[derive(Clone, Copy, Debug)]
struct VertexAttribState {
    enabled: bool,
    buffer: u32,
    size: i32,
    type_: u32,
    normalized: bool,
    stride: i32,
    offset: usize,
}

impl Default for VertexAttribState {
    fn default() -> Self {
        Self {
            enabled: false,
            buffer: 0,
            size: 4,
            type_: gl::FLOAT,
            normalized: false,
            stride: 0,
            offset: 0,
        }
    }
}

#[derive(Clone, Debug)]
struct VaoState {
    attribs: [VertexAttribState; MAX_VERTEX_ATTRIBS],
    element_array_buffer: u32,
}

impl Default for VaoState {
    fn default() -> Self {
        Self {
            attribs: [VertexAttribState::default(); MAX_VERTEX_ATTRIBS],
            element_array_buffer: 0,
        }
    }
}

struct GlShader {
    shader_type: u32,
    source: String,
    compiled: bool,
    info_log: String,
    transpiled: Option<TranspiledShader>,
    bytecode: Vec<u8>,
    deleted: bool,
}

struct ProgramUniform {
    glsl_type: GlslType,
    vs_offset: Option<usize>,
    ps_offset: Option<usize>,
    sampler_slot: Option<u32>,
    tex_unit: i32,
}

struct GlProgram {
    attached_vs: Option<u32>,
    attached_fs: Option<u32>,
    linked: bool,
    info_log: String,
    vs: Option<ID3D11VertexShader>,
    ps: Option<ID3D11PixelShader>,
    vs_bytecode: Vec<u8>,
    attribs: Vec<AttribDesc>,
    uniforms: Vec<ProgramUniform>,
    uniform_by_name: HashMap<String, i32>,
    vs_cb_cpu: Vec<u8>,
    vs_cb_gpu: Option<ID3D11Buffer>,
    vs_cb_dirty: bool,
    ps_cb_cpu: Vec<u8>,
    ps_cb_gpu: Option<ID3D11Buffer>,
    ps_cb_dirty: bool,
    input_layouts: HashMap<Vec<(u32, i32)>, ID3D11InputLayout>,
    deleted: bool,
}

struct GlTexture {
    width: u32,
    height: u32,
    min_filter: u32,
    mag_filter: u32,
    wrap_s: u32,
    wrap_t: u32,
    _tex: Option<ID3D11Texture2D>,
    srv: Option<ID3D11ShaderResourceView>,
}

impl Default for GlTexture {
    fn default() -> Self {
        Self {
            width: 0,
            height: 0,
            min_filter: gl::NEAREST_MIPMAP_LINEAR,
            mag_filter: gl::LINEAR,
            wrap_s: gl::REPEAT,
            wrap_t: gl::REPEAT,
            _tex: None,
            srv: None,
        }
    }
}

// ============================================================================
// WebGlContext (Public WebGL 1.0 + WebGL 2.0 Direct3D 11 Implementation)
// ============================================================================

#[allow(dead_code)]
pub struct WebGlContext {
    device: ID3D11Device,
    ctx: ID3D11DeviceContext,
    targets: OffscreenTargets,
    width: u32,
    height: u32,
    is_webgl2: bool,
    adapter_name: String,
    max_texture_size: i32,

    clear_color: [f32; 4],
    clear_depth: f32,
    clear_stencil: u8,
    viewport: (i32, i32, i32, i32),
    scissor: (i32, i32, i32, i32),
    depth_range: (f32, f32),

    blend_enabled: bool,
    blend_src_rgb: u32,
    blend_dst_rgb: u32,
    blend_src_alpha: u32,
    blend_dst_alpha: u32,
    blend_eq_rgb: u32,
    blend_eq_alpha: u32,
    blend_color: [f32; 4],
    color_mask: [bool; 4],

    depth_test: bool,
    depth_write: bool,
    depth_func: u32,

    cull_enabled: bool,
    cull_mode: u32,
    front_face: u32,
    scissor_enabled: bool,

    unpack_alignment: u32,
    unpack_flip_y: bool,
    unpack_premultiply_alpha: bool,

    next_id: u32,
    buffers: HashMap<u32, GlBuffer>,
    bound_array_buffer: u32,
    bound_uniform_buffer: u32,

    vaos: HashMap<u32, VaoState>,
    bound_vao: u32,

    shaders: HashMap<u32, GlShader>,
    programs: HashMap<u32, GlProgram>,
    current_program: u32,

    textures: HashMap<u32, GlTexture>,
    active_tex_unit: usize,
    bound_textures_2d: [u32; MAX_TEXTURE_UNITS],

    blend_cache: HashMap<BlendKey, ID3D11BlendState>,
    depth_cache: HashMap<DepthStencilKey, ID3D11DepthStencilState>,
    raster_cache: HashMap<RasterizerKey, ID3D11RasterizerState>,
    sampler_cache: HashMap<SamplerKey, ID3D11SamplerState>,

    default_vertex_buf: ID3D11Buffer,
    _fallback_tex: ID3D11Texture2D,
    fallback_srv: ID3D11ShaderResourceView,
    scratch_index_buf: Option<ID3D11Buffer>,
    scratch_index_cap: u32,

    last_error: u32,
}

#[allow(dead_code)]
impl WebGlContext {
    pub fn new(width: u32, height: u32, is_webgl2: bool) -> Result<Self, String> {
        let w = width.clamp(1, MAX_SURFACE_DIM);
        let h = height.clamp(1, MAX_SURFACE_DIM);
        let device = acquire_d3d11_device()?;
        let ctx = unsafe { device.GetImmediateContext() }
            .map_err(|e| format!("GetImmediateContext failed: {e}"))?;
        let targets = OffscreenTargets::create(&device, w, h)?;
        let adapter_name = query_adapter_name(&device);
        let feature_level = unsafe { device.GetFeatureLevel() };
        let max_texture_size = if feature_level.0 >= D3D_FEATURE_LEVEL_11_0.0 {
            16384
        } else {
            8192
        };

        let default_vert: [f32; 4] = [0.0, 0.0, 0.0, 1.0];
        let default_bytes = unsafe {
            std::slice::from_raw_parts(default_vert.as_ptr() as *const u8, std::mem::size_of_val(&default_vert))
        };
        let default_vertex_buf = create_d3d_buffer(
            &device,
            16,
            D3D11_BIND_VERTEX_BUFFER.0 as u32,
            Some(default_bytes),
        )?;
        let (fallback_tex, fallback_srv) = create_fallback_texture(&device)?;

        let mut vaos = HashMap::new();
        vaos.insert(0, VaoState::default());

        let mut context = Self {
            device,
            ctx,
            targets,
            width: w,
            height: h,
            is_webgl2,
            adapter_name,
            max_texture_size,

            clear_color: [0.0, 0.0, 0.0, 0.0],
            clear_depth: 1.0,
            clear_stencil: 0,
            viewport: (0, 0, w as i32, h as i32),
            scissor: (0, 0, w as i32, h as i32),
            depth_range: (0.0, 1.0),

            blend_enabled: false,
            blend_src_rgb: gl::ONE,
            blend_dst_rgb: gl::ZERO,
            blend_src_alpha: gl::ONE,
            blend_dst_alpha: gl::ZERO,
            blend_eq_rgb: gl::FUNC_ADD,
            blend_eq_alpha: gl::FUNC_ADD,
            blend_color: [0.0, 0.0, 0.0, 0.0],
            color_mask: [true, true, true, true],

            depth_test: false,
            depth_write: true,
            depth_func: gl::LESS,

            cull_enabled: false,
            cull_mode: gl::BACK,
            front_face: gl::CCW,
            scissor_enabled: false,

            unpack_alignment: 4,
            unpack_flip_y: false,
            unpack_premultiply_alpha: false,

            next_id: 1,
            buffers: HashMap::new(),
            bound_array_buffer: 0,
            bound_uniform_buffer: 0,

            vaos,
            bound_vao: 0,

            shaders: HashMap::new(),
            programs: HashMap::new(),
            current_program: 0,

            textures: HashMap::new(),
            active_tex_unit: 0,
            bound_textures_2d: [0; MAX_TEXTURE_UNITS],

            blend_cache: HashMap::new(),
            depth_cache: HashMap::new(),
            raster_cache: HashMap::new(),
            sampler_cache: HashMap::new(),

            default_vertex_buf,
            _fallback_tex: fallback_tex,
            fallback_srv,
            scratch_index_buf: None,
            scratch_index_cap: 0,

            last_error: gl::NO_ERROR,
        };
        context.clear(gl::COLOR_BUFFER_BIT | gl::DEPTH_BUFFER_BIT | gl::STENCIL_BUFFER_BIT);
        Ok(context)
    }

    pub fn resize(&mut self, width: u32, height: u32) -> Result<(), String> {
        let w = width.clamp(1, MAX_SURFACE_DIM);
        let h = height.clamp(1, MAX_SURFACE_DIM);
        if w == self.width && h == self.height {
            return Ok(());
        }
        unsafe {
            self.ctx
                .OMSetRenderTargets(None, None::<&ID3D11DepthStencilView>);
        }
        self.targets = OffscreenTargets::create(&self.device, w, h)?;
        self.width = w;
        self.height = h;
        self.clear(gl::COLOR_BUFFER_BIT | gl::DEPTH_BUFFER_BIT | gl::STENCIL_BUFFER_BIT);
        Ok(())
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    pub fn is_webgl2(&self) -> bool {
        self.is_webgl2
    }

    pub fn renderer_info(&self) -> String {
        format!("Madify Direct3D 11 ({})", self.adapter_name)
    }

    pub fn get_error(&mut self) -> u32 {
        let err = self.last_error;
        self.last_error = gl::NO_ERROR;
        err
    }

    fn set_error(&mut self, code: u32) {
        if self.last_error == gl::NO_ERROR {
            self.last_error = code;
        }
    }

    fn alloc_id(&mut self) -> u32 {
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1).max(1);
        id
    }

    pub fn get_parameter_string(&self, pname: u32) -> Option<String> {
        match pname {
            gl::VENDOR => Some("Madify".into()),
            gl::RENDERER => Some(self.renderer_info()),
            gl::VERSION => Some(if self.is_webgl2 {
                "WebGL 2.0 (Direct3D 11)".into()
            } else {
                "WebGL 1.0 (Direct3D 11)".into()
            }),
            gl::SHADING_LANGUAGE_VERSION => Some(if self.is_webgl2 {
                "WebGL GLSL ES 3.00 (HLSL SM 4.0)".into()
            } else {
                "WebGL GLSL ES 1.00 (HLSL SM 4.0)".into()
            }),
            _ => None,
        }
    }

    pub fn get_parameter_i32(&self, pname: u32) -> Option<i32> {
        match pname {
            gl::MAX_TEXTURE_SIZE
            | gl::MAX_CUBE_MAP_TEXTURE_SIZE
            | gl::MAX_RENDERBUFFER_SIZE => Some(self.max_texture_size),
            gl::MAX_VERTEX_ATTRIBS => Some(MAX_VERTEX_ATTRIBS as i32),
            gl::MAX_TEXTURE_IMAGE_UNITS
            | gl::MAX_VERTEX_TEXTURE_IMAGE_UNITS
            | gl::MAX_COMBINED_TEXTURE_IMAGE_UNITS => Some(MAX_TEXTURE_UNITS as i32),
            gl::MAX_VERTEX_UNIFORM_VECTORS | gl::MAX_FRAGMENT_UNIFORM_VECTORS => Some(256),
            gl::MAX_VARYING_VECTORS => Some(15),
            gl::RED_BITS | gl::GREEN_BITS | gl::BLUE_BITS | gl::ALPHA_BITS => Some(8),
            gl::DEPTH_BITS => Some(24),
            gl::STENCIL_BITS => Some(8),
            gl::SUBPIXEL_BITS => Some(4),
            gl::UNPACK_ALIGNMENT => Some(self.unpack_alignment as i32),
            _ => None,
        }
    }

    // ---- Viewport, Scissor, Clear, Pipeline State ----

    pub fn viewport(&mut self, x: i32, y: i32, width: i32, height: i32) {
        if width < 0 || height < 0 {
            self.set_error(gl::INVALID_VALUE);
            return;
        }
        self.viewport = (x, y, width, height);
    }

    pub fn scissor(&mut self, x: i32, y: i32, width: i32, height: i32) {
        if width < 0 || height < 0 {
            self.set_error(gl::INVALID_VALUE);
            return;
        }
        self.scissor = (x, y, width, height);
    }

    pub fn clear_color(&mut self, r: f32, g: f32, b: f32, a: f32) {
        self.clear_color = [
            r.clamp(0.0, 1.0),
            g.clamp(0.0, 1.0),
            b.clamp(0.0, 1.0),
            a.clamp(0.0, 1.0),
        ];
    }

    pub fn clear_depth(&mut self, depth: f32) {
        self.clear_depth = depth.clamp(0.0, 1.0);
    }

    pub fn clear_stencil(&mut self, s: i32) {
        self.clear_stencil = (s & 0xFF) as u8;
    }

    pub fn clear(&mut self, mask: u32) {
        let valid = gl::COLOR_BUFFER_BIT | gl::DEPTH_BUFFER_BIT | gl::STENCIL_BUFFER_BIT;
        if mask & !valid != 0 {
            self.set_error(gl::INVALID_VALUE);
            return;
        }
        unsafe {
            if mask & gl::COLOR_BUFFER_BIT != 0 {
                self.ctx
                    .ClearRenderTargetView(&self.targets.rtv, &self.clear_color);
            }
            let mut ds_flags = 0u32;
            if mask & gl::DEPTH_BUFFER_BIT != 0 {
                ds_flags |= D3D11_CLEAR_DEPTH.0;
            }
            if mask & gl::STENCIL_BUFFER_BIT != 0 {
                ds_flags |= D3D11_CLEAR_STENCIL.0;
            }
            if ds_flags != 0 {
                self.ctx.ClearDepthStencilView(
                    &self.targets.dsv,
                    ds_flags,
                    self.clear_depth,
                    self.clear_stencil,
                );
            }
        }
    }

    pub fn enable(&mut self, cap: u32) {
        self.set_cap(cap, true);
    }

    pub fn disable(&mut self, cap: u32) {
        self.set_cap(cap, false);
    }

    fn set_cap(&mut self, cap: u32, enabled: bool) {
        match cap {
            gl::BLEND => self.blend_enabled = enabled,
            gl::DEPTH_TEST => self.depth_test = enabled,
            gl::CULL_FACE => self.cull_enabled = enabled,
            gl::SCISSOR_TEST => self.scissor_enabled = enabled,
            gl::DITHER | gl::STENCIL_TEST | gl::POLYGON_OFFSET_FILL => {}
            _ => self.set_error(gl::INVALID_ENUM),
        }
    }

    pub fn blend_func(&mut self, sfactor: u32, dfactor: u32) {
        self.blend_func_separate(sfactor, dfactor, sfactor, dfactor);
    }

    pub fn blend_func_separate(
        &mut self,
        src_rgb: u32,
        dst_rgb: u32,
        src_alpha: u32,
        dst_alpha: u32,
    ) {
        if map_blend_factor(src_rgb).is_none()
            || map_blend_factor(dst_rgb).is_none()
            || map_blend_factor(src_alpha).is_none()
            || map_blend_factor(dst_alpha).is_none()
        {
            self.set_error(gl::INVALID_ENUM);
            return;
        }
        self.blend_src_rgb = src_rgb;
        self.blend_dst_rgb = dst_rgb;
        self.blend_src_alpha = src_alpha;
        self.blend_dst_alpha = dst_alpha;
    }

    pub fn blend_equation(&mut self, mode: u32) {
        if map_blend_op(mode).is_none() {
            self.set_error(gl::INVALID_ENUM);
            return;
        }
        self.blend_eq_rgb = mode;
        self.blend_eq_alpha = mode;
    }

    pub fn blend_color(&mut self, r: f32, g: f32, b: f32, a: f32) {
        self.blend_color = [
            r.clamp(0.0, 1.0),
            g.clamp(0.0, 1.0),
            b.clamp(0.0, 1.0),
            a.clamp(0.0, 1.0),
        ];
    }

    pub fn depth_func(&mut self, func: u32) {
        if map_comparison_func(func).is_none() {
            self.set_error(gl::INVALID_ENUM);
            return;
        }
        self.depth_func = func;
    }

    pub fn depth_mask(&mut self, flag: bool) {
        self.depth_write = flag;
    }

    pub fn depth_range(&mut self, near: f32, far: f32) {
        self.depth_range = (near.clamp(0.0, 1.0), far.clamp(0.0, 1.0));
    }

    pub fn color_mask(&mut self, r: bool, g: bool, b: bool, a: bool) {
        self.color_mask = [r, g, b, a];
    }

    pub fn cull_face(&mut self, mode: u32) {
        match mode {
            gl::FRONT | gl::BACK | gl::FRONT_AND_BACK => self.cull_mode = mode,
            _ => self.set_error(gl::INVALID_ENUM),
        }
    }

    pub fn front_face(&mut self, mode: u32) {
        match mode {
            gl::CCW | gl::CW => self.front_face = mode,
            _ => self.set_error(gl::INVALID_ENUM),
        }
    }

    pub fn pixel_storei(&mut self, pname: u32, param: i32) {
        match pname {
            gl::UNPACK_ALIGNMENT => {
                if matches!(param, 1 | 2 | 4 | 8) {
                    self.unpack_alignment = param as u32;
                } else {
                    self.set_error(gl::INVALID_VALUE);
                }
            }
            gl::UNPACK_FLIP_Y_WEBGL => self.unpack_flip_y = param != 0,
            gl::UNPACK_PREMULTIPLY_ALPHA_WEBGL => self.unpack_premultiply_alpha = param != 0,
            _ => self.set_error(gl::INVALID_ENUM),
        }
    }

    // ---- Buffers & VAOs ----

    pub fn create_buffer(&mut self) -> u32 {
        let id = self.alloc_id();
        self.buffers.insert(
            id,
            GlBuffer {
                data: Vec::new(),
                gpu: None,
                gpu_capacity: 0,
            },
        );
        id
    }

    pub fn bind_buffer(&mut self, target: u32, buffer: u32) {
        if buffer != 0 && !self.buffers.contains_key(&buffer) {
            self.set_error(gl::INVALID_OPERATION);
            return;
        }
        match target {
            gl::ARRAY_BUFFER => self.bound_array_buffer = buffer,
            gl::ELEMENT_ARRAY_BUFFER => {
                if let Some(vao) = self.vaos.get_mut(&self.bound_vao) {
                    vao.element_array_buffer = buffer;
                }
            }
            gl::UNIFORM_BUFFER if self.is_webgl2 => self.bound_uniform_buffer = buffer,
            _ => self.set_error(gl::INVALID_ENUM),
        }
    }

    fn bound_buffer_for_target(&self, target: u32) -> Result<u32, u32> {
        match target {
            gl::ARRAY_BUFFER => Ok(self.bound_array_buffer),
            gl::ELEMENT_ARRAY_BUFFER => Ok(self
                .vaos
                .get(&self.bound_vao)
                .map_or(0, |v| v.element_array_buffer)),
            gl::UNIFORM_BUFFER if self.is_webgl2 => Ok(self.bound_uniform_buffer),
            _ => Err(gl::INVALID_ENUM),
        }
    }

    pub fn buffer_data(&mut self, target: u32, data: &[u8], usage: u32) {
        if !matches!(usage, gl::STATIC_DRAW | gl::DYNAMIC_DRAW | gl::STREAM_DRAW) {
            self.set_error(gl::INVALID_ENUM);
            return;
        }
        let buf_id = match self.bound_buffer_for_target(target) {
            Ok(id) if id != 0 => id,
            Ok(_) => {
                self.set_error(gl::INVALID_OPERATION);
                return;
            }
            Err(e) => {
                self.set_error(e);
                return;
            }
        };

        let bind_flags = (D3D11_BIND_VERTEX_BUFFER.0 | D3D11_BIND_INDEX_BUFFER.0) as u32;
        let alloc_size = (data.len() as u32).max(4);
        let padded: Vec<u8>;
        let init_slice = if data.len() < 4 {
            padded = {
                let mut v = vec![0u8; 4];
                v[..data.len()].copy_from_slice(data);
                v
            };
            padded.as_slice()
        } else {
            data
        };

        match create_d3d_buffer(&self.device, alloc_size, bind_flags, Some(init_slice)) {
            Ok(gpu_buf) => {
                if let Some(entry) = self.buffers.get_mut(&buf_id) {
                    entry.data.clear();
                    entry.data.extend_from_slice(data);
                    entry.gpu = Some(gpu_buf);
                    entry.gpu_capacity = alloc_size;
                }
            }
            Err(_) => self.set_error(gl::OUT_OF_MEMORY),
        }
    }

    pub fn buffer_sub_data(&mut self, target: u32, offset: usize, data: &[u8]) {
        let buf_id = match self.bound_buffer_for_target(target) {
            Ok(id) if id != 0 => id,
            Ok(_) => {
                self.set_error(gl::INVALID_OPERATION);
                return;
            }
            Err(e) => {
                self.set_error(e);
                return;
            }
        };
        let Some(entry) = self.buffers.get_mut(&buf_id) else {
            self.set_error(gl::INVALID_OPERATION);
            return;
        };
        let Some(end) = offset.checked_add(data.len()) else {
            self.set_error(gl::INVALID_VALUE);
            return;
        };
        if end > entry.data.len() {
            self.set_error(gl::INVALID_VALUE);
            return;
        }
        entry.data[offset..end].copy_from_slice(data);
        if let Some(ref gpu) = entry.gpu {
            if entry.data.len() >= 4 && entry.data.len() as u32 == entry.gpu_capacity {
                unsafe {
                    self.ctx.UpdateSubresource(
                        gpu,
                        0,
                        None,
                        entry.data.as_ptr() as *const c_void,
                        0,
                        0,
                    );
                }
            } else {
                let mut padded = vec![0u8; entry.gpu_capacity as usize];
                let n = entry.data.len().min(padded.len());
                padded[..n].copy_from_slice(&entry.data[..n]);
                unsafe {
                    self.ctx.UpdateSubresource(
                        gpu,
                        0,
                        None,
                        padded.as_ptr() as *const c_void,
                        0,
                        0,
                    );
                }
            }
        }
    }

    pub fn delete_buffer(&mut self, buffer: u32) {
        if buffer == 0 {
            return;
        }
        self.buffers.remove(&buffer);
        if self.bound_array_buffer == buffer {
            self.bound_array_buffer = 0;
        }
        if self.bound_uniform_buffer == buffer {
            self.bound_uniform_buffer = 0;
        }
        for vao in self.vaos.values_mut() {
            if vao.element_array_buffer == buffer {
                vao.element_array_buffer = 0;
            }
            for attr in &mut vao.attribs {
                if attr.buffer == buffer {
                    attr.buffer = 0;
                }
            }
        }
    }

    pub fn create_vertex_array(&mut self) -> u32 {
        let id = self.alloc_id();
        self.vaos.insert(id, VaoState::default());
        id
    }

    pub fn bind_vertex_array(&mut self, vao: u32) {
        if !self.vaos.contains_key(&vao) {
            self.set_error(gl::INVALID_OPERATION);
            return;
        }
        self.bound_vao = vao;
    }

    pub fn delete_vertex_array(&mut self, vao: u32) {
        if vao == 0 {
            return;
        }
        self.vaos.remove(&vao);
        if self.bound_vao == vao {
            self.bound_vao = 0;
        }
    }

    // ---- Shaders & Programs ----

    pub fn create_shader(&mut self, shader_type: u32) -> u32 {
        if shader_type != gl::VERTEX_SHADER && shader_type != gl::FRAGMENT_SHADER {
            self.set_error(gl::INVALID_ENUM);
            return 0;
        }
        let id = self.alloc_id();
        self.shaders.insert(
            id,
            GlShader {
                shader_type,
                source: String::new(),
                compiled: false,
                info_log: String::new(),
                transpiled: None,
                bytecode: Vec::new(),
                deleted: false,
            },
        );
        id
    }

    pub fn shader_source(&mut self, shader: u32, source: &str) {
        let Some(sh) = self.shaders.get_mut(&shader) else {
            self.set_error(gl::INVALID_VALUE);
            return;
        };
        sh.source = source.to_string();
    }

    pub fn compile_shader(&mut self, shader: u32) {
        let Some(sh) = self.shaders.get_mut(&shader) else {
            self.set_error(gl::INVALID_VALUE);
            return;
        };
        let stage = if sh.shader_type == gl::VERTEX_SHADER {
            GlslStage::Vertex
        } else {
            GlslStage::Fragment
        };
        sh.compiled = false;
        sh.info_log.clear();
        sh.transpiled = None;
        sh.bytecode.clear();

        match transpile_glsl_to_hlsl(&sh.source, stage, None) {
            Ok(transpiled) => match compile_hlsl_d3d(&transpiled.hlsl, stage) {
                Ok(bytecode) => {
                    sh.compiled = true;
                    sh.transpiled = Some(transpiled);
                    sh.bytecode = bytecode;
                }
                Err(diag) => {
                    sh.info_log = diag;
                }
            },
            Err(err) => {
                sh.info_log = err;
            }
        }
    }

    pub fn get_shader_parameter(&self, shader: u32, pname: u32) -> i32 {
        let Some(sh) = self.shaders.get(&shader) else {
            return 0;
        };
        match pname {
            gl::SHADER_TYPE => sh.shader_type as i32,
            gl::COMPILE_STATUS => i32::from(sh.compiled),
            gl::DELETE_STATUS => i32::from(sh.deleted),
            _ => 0,
        }
    }

    pub fn get_shader_info_log(&self, shader: u32) -> String {
        self.shaders
            .get(&shader)
            .map(|s| s.info_log.clone())
            .unwrap_or_default()
    }

    pub fn delete_shader(&mut self, shader: u32) {
        if let Some(sh) = self.shaders.get_mut(&shader) {
            sh.deleted = true;
        }
    }

    pub fn create_program(&mut self) -> u32 {
        let id = self.alloc_id();
        self.programs.insert(
            id,
            GlProgram {
                attached_vs: None,
                attached_fs: None,
                linked: false,
                info_log: String::new(),
                vs: None,
                ps: None,
                vs_bytecode: Vec::new(),
                attribs: Vec::new(),
                uniforms: Vec::new(),
                uniform_by_name: HashMap::new(),
                vs_cb_cpu: Vec::new(),
                vs_cb_gpu: None,
                vs_cb_dirty: false,
                ps_cb_cpu: Vec::new(),
                ps_cb_gpu: None,
                ps_cb_dirty: false,
                input_layouts: HashMap::new(),
                deleted: false,
            },
        );
        id
    }

    pub fn attach_shader(&mut self, program: u32, shader: u32) {
        let Some(shader_type) = self.shaders.get(&shader).map(|s| s.shader_type) else {
            self.set_error(gl::INVALID_VALUE);
            return;
        };
        let Some(prog) = self.programs.get_mut(&program) else {
            self.set_error(gl::INVALID_VALUE);
            return;
        };
        if shader_type == gl::VERTEX_SHADER {
            prog.attached_vs = Some(shader);
        } else {
            prog.attached_fs = Some(shader);
        }
    }

    pub fn link_program(&mut self, program: u32) {
        let Some((vs_id, fs_id)) = self
            .programs
            .get(&program)
            .map(|p| (p.attached_vs, p.attached_fs))
        else {
            self.set_error(gl::INVALID_VALUE);
            return;
        };

        let (Some(vs_id), Some(fs_id)) = (vs_id, fs_id) else {
            if let Some(p) = self.programs.get_mut(&program) {
                p.linked = false;
                p.info_log = "Program requires both vertex and fragment shaders".into();
            }
            return;
        };

        let (vs_compiled, vs_trans, vs_bytes, fs_compiled, fs_source, fs_trans_init, fs_bytes_init) = {
            let Some(vs_sh) = self.shaders.get(&vs_id) else {
                return;
            };
            let Some(fs_sh) = self.shaders.get(&fs_id) else {
                return;
            };
            (
                vs_sh.compiled,
                vs_sh.transpiled.clone(),
                vs_sh.bytecode.clone(),
                fs_sh.compiled,
                fs_sh.source.clone(),
                fs_sh.transpiled.clone(),
                fs_sh.bytecode.clone(),
            )
        };

        if !vs_compiled || !fs_compiled {
            if let Some(p) = self.programs.get_mut(&program) {
                p.linked = false;
                p.info_log = "Attached shader is not compiled".into();
            }
            return;
        }

        let (Some(vs_trans), Some(mut fs_trans)) = (vs_trans, fs_trans_init) else {
            return;
        };
        let mut fs_bytes = fs_bytes_init;

        // Ensure fragment shader input TEXCOORD semantics match vertex shader outputs by name.
        let vs_sem_map: HashMap<String, u32> = vs_trans
            .varyings
            .iter()
            .map(|v| (v.name.clone(), v.semantic_index))
            .collect();
        let needs_fs_remap = fs_trans
            .varyings
            .iter()
            .any(|v| vs_sem_map.get(&v.name) != Some(&v.semantic_index));
        if needs_fs_remap {
            match transpile_glsl_to_hlsl(&fs_source, GlslStage::Fragment, Some(&vs_sem_map))
                .and_then(|t| compile_hlsl_d3d(&t.hlsl, GlslStage::Fragment).map(|b| (t, b)))
            {
                Ok((remapped, bytes)) => {
                    fs_trans = remapped;
                    fs_bytes = bytes;
                }
                Err(err) => {
                    if let Some(p) = self.programs.get_mut(&program) {
                        p.linked = false;
                        p.info_log = format!("Varying link recompile failed: {err}");
                    }
                    return;
                }
            }
        }

        let mut d3d_vs: Option<ID3D11VertexShader> = None;
        if let Err(e) = unsafe {
            self.device
                .CreateVertexShader(&vs_bytes, None::<&ID3D11ClassLinkage>, Some(&mut d3d_vs))
        } {
            if let Some(p) = self.programs.get_mut(&program) {
                p.linked = false;
                p.info_log = format!("CreateVertexShader failed: {e}");
            }
            return;
        }
        let mut d3d_ps: Option<ID3D11PixelShader> = None;
        if let Err(e) = unsafe {
            self.device
                .CreatePixelShader(&fs_bytes, None::<&ID3D11ClassLinkage>, Some(&mut d3d_ps))
        } {
            if let Some(p) = self.programs.get_mut(&program) {
                p.linked = false;
                p.info_log = format!("CreatePixelShader failed: {e}");
            }
            return;
        }

        // Build unified uniform table across VS and PS constant buffers + samplers.
        let mut uniforms: Vec<ProgramUniform> = Vec::new();
        let mut uniform_by_name: HashMap<String, i32> = HashMap::new();

        for u in &vs_trans.uniforms {
            let loc = uniforms.len() as i32;
            uniform_by_name.insert(u.name.clone(), loc);
            uniforms.push(ProgramUniform {
                glsl_type: u.glsl_type,
                vs_offset: if u.sampler_slot.is_none() {
                    Some(u.byte_offset)
                } else {
                    None
                },
                ps_offset: None,
                sampler_slot: u.sampler_slot,
                tex_unit: 0,
            });
        }
        for u in &fs_trans.uniforms {
            if let Some(&loc) = uniform_by_name.get(&u.name) {
                let entry = &mut uniforms[loc as usize];
                if u.sampler_slot.is_none() {
                    entry.ps_offset = Some(u.byte_offset);
                } else {
                    entry.sampler_slot = u.sampler_slot;
                }
            } else {
                let loc = uniforms.len() as i32;
                uniform_by_name.insert(u.name.clone(), loc);
                uniforms.push(ProgramUniform {
                    glsl_type: u.glsl_type,
                    vs_offset: None,
                    ps_offset: if u.sampler_slot.is_none() {
                        Some(u.byte_offset)
                    } else {
                        None
                    },
                    sampler_slot: u.sampler_slot,
                    tex_unit: 0,
                });
            }
        }

        let vs_cb_gpu = if vs_trans.cbuffer_size > 0 {
            match create_d3d_buffer(
                &self.device,
                vs_trans.cbuffer_size as u32,
                D3D11_BIND_CONSTANT_BUFFER.0 as u32,
                None,
            ) {
                Ok(b) => Some(b),
                Err(e) => {
                    if let Some(p) = self.programs.get_mut(&program) {
                        p.linked = false;
                        p.info_log = e;
                    }
                    return;
                }
            }
        } else {
            None
        };

        let ps_cb_gpu = if fs_trans.cbuffer_size > 0 {
            match create_d3d_buffer(
                &self.device,
                fs_trans.cbuffer_size as u32,
                D3D11_BIND_CONSTANT_BUFFER.0 as u32,
                None,
            ) {
                Ok(b) => Some(b),
                Err(e) => {
                    if let Some(p) = self.programs.get_mut(&program) {
                        p.linked = false;
                        p.info_log = e;
                    }
                    return;
                }
            }
        } else {
            None
        };

        if let Some(p) = self.programs.get_mut(&program) {
            p.linked = true;
            p.info_log.clear();
            p.vs = d3d_vs;
            p.ps = d3d_ps;
            p.vs_bytecode = vs_bytes;
            p.attribs = vs_trans.attribs;
            p.uniforms = uniforms;
            p.uniform_by_name = uniform_by_name;
            p.vs_cb_cpu = vec![0u8; vs_trans.cbuffer_size];
            p.vs_cb_gpu = vs_cb_gpu;
            p.vs_cb_dirty = vs_trans.cbuffer_size > 0;
            p.ps_cb_cpu = vec![0u8; fs_trans.cbuffer_size];
            p.ps_cb_gpu = ps_cb_gpu;
            p.ps_cb_dirty = fs_trans.cbuffer_size > 0;
            p.input_layouts.clear();
        }
    }

    pub fn use_program(&mut self, program: u32) {
        if program == 0 {
            self.current_program = 0;
            return;
        }
        let Some(p) = self.programs.get(&program) else {
            self.set_error(gl::INVALID_VALUE);
            return;
        };
        if !p.linked {
            self.set_error(gl::INVALID_OPERATION);
            return;
        }
        self.current_program = program;
    }

    pub fn get_program_parameter(&self, program: u32, pname: u32) -> i32 {
        let Some(p) = self.programs.get(&program) else {
            return 0;
        };
        match pname {
            gl::LINK_STATUS => i32::from(p.linked),
            gl::VALIDATE_STATUS => i32::from(p.linked),
            gl::DELETE_STATUS => i32::from(p.deleted),
            gl::ATTACHED_SHADERS => i32::from(p.attached_vs.is_some()) + i32::from(p.attached_fs.is_some()),
            gl::ACTIVE_ATTRIBUTES => p.attribs.len() as i32,
            gl::ACTIVE_UNIFORMS => p.uniforms.len() as i32,
            _ => 0,
        }
    }

    pub fn get_program_info_log(&self, program: u32) -> String {
        self.programs
            .get(&program)
            .map(|p| p.info_log.clone())
            .unwrap_or_default()
    }

    pub fn delete_program(&mut self, program: u32) {
        if program == 0 {
            return;
        }
        if self.current_program == program {
            if let Some(p) = self.programs.get_mut(&program) {
                p.deleted = true;
            }
        } else {
            self.programs.remove(&program);
        }
    }

    // ---- Vertex Attributes ----

    pub fn get_attrib_location(&self, program: u32, name: &str) -> i32 {
        let Some(p) = self.programs.get(&program) else {
            return -1;
        };
        if !p.linked {
            return -1;
        }
        p.attribs
            .iter()
            .find(|a| a.name == name)
            .map_or(-1, |a| a.location as i32)
    }

    pub fn enable_vertex_attrib_array(&mut self, index: u32) {
        if (index as usize) >= MAX_VERTEX_ATTRIBS {
            self.set_error(gl::INVALID_VALUE);
            return;
        }
        if let Some(vao) = self.vaos.get_mut(&self.bound_vao) {
            vao.attribs[index as usize].enabled = true;
        }
    }

    pub fn disable_vertex_attrib_array(&mut self, index: u32) {
        if (index as usize) >= MAX_VERTEX_ATTRIBS {
            self.set_error(gl::INVALID_VALUE);
            return;
        }
        if let Some(vao) = self.vaos.get_mut(&self.bound_vao) {
            vao.attribs[index as usize].enabled = false;
        }
    }

    pub fn vertex_attrib_pointer(
        &mut self,
        index: u32,
        size: i32,
        type_: u32,
        normalized: bool,
        stride: i32,
        offset: usize,
    ) {
        if (index as usize) >= MAX_VERTEX_ATTRIBS || !(1..=4).contains(&size) || stride < 0 {
            self.set_error(gl::INVALID_VALUE);
            return;
        }
        if attrib_component_bytes(type_).is_none() {
            self.set_error(gl::INVALID_ENUM);
            return;
        }
        let buf = self.bound_array_buffer;
        if let Some(vao) = self.vaos.get_mut(&self.bound_vao) {
            let slot = &mut vao.attribs[index as usize];
            slot.buffer = buf;
            slot.size = size;
            slot.type_ = type_;
            slot.normalized = normalized;
            slot.stride = stride;
            slot.offset = offset;
        }
    }

    // ---- Uniforms ----

    pub fn get_uniform_location(&self, program: u32, name: &str) -> Option<i32> {
        let p = self.programs.get(&program)?;
        if !p.linked {
            return None;
        }
        let key = name.strip_suffix("[0]").unwrap_or(name);
        p.uniform_by_name.get(key).copied()
    }

    fn write_uniform_bytes(&mut self, location: i32, bytes: &[u8]) {
        if location < 0 || self.current_program == 0 {
            return;
        }
        let Some(prog) = self.programs.get_mut(&self.current_program) else {
            return;
        };
        let Some(entry) = prog.uniforms.get(location as usize) else {
            return;
        };
        if let Some(off) = entry.vs_offset {
            let end = (off + bytes.len()).min(prog.vs_cb_cpu.len());
            if off < end {
                prog.vs_cb_cpu[off..end].copy_from_slice(&bytes[..end - off]);
                prog.vs_cb_dirty = true;
            }
        }
        if let Some(off) = entry.ps_offset {
            let end = (off + bytes.len()).min(prog.ps_cb_cpu.len());
            if off < end {
                prog.ps_cb_cpu[off..end].copy_from_slice(&bytes[..end - off]);
                prog.ps_cb_dirty = true;
            }
        }
    }

    pub fn uniform1f(&mut self, location: i32, x: f32) {
        self.write_uniform_bytes(location, &x.to_le_bytes());
    }

    pub fn uniform2f(&mut self, location: i32, x: f32, y: f32) {
        let mut bytes = [0u8; 8];
        bytes[0..4].copy_from_slice(&x.to_le_bytes());
        bytes[4..8].copy_from_slice(&y.to_le_bytes());
        self.write_uniform_bytes(location, &bytes);
    }

    pub fn uniform3f(&mut self, location: i32, x: f32, y: f32, z: f32) {
        let mut bytes = [0u8; 12];
        bytes[0..4].copy_from_slice(&x.to_le_bytes());
        bytes[4..8].copy_from_slice(&y.to_le_bytes());
        bytes[8..12].copy_from_slice(&z.to_le_bytes());
        self.write_uniform_bytes(location, &bytes);
    }

    pub fn uniform4f(&mut self, location: i32, x: f32, y: f32, z: f32, w: f32) {
        let mut bytes = [0u8; 16];
        bytes[0..4].copy_from_slice(&x.to_le_bytes());
        bytes[4..8].copy_from_slice(&y.to_le_bytes());
        bytes[8..12].copy_from_slice(&z.to_le_bytes());
        bytes[12..16].copy_from_slice(&w.to_le_bytes());
        self.write_uniform_bytes(location, &bytes);
    }

    pub fn uniform1i(&mut self, location: i32, x: i32) {
        if location < 0 || self.current_program == 0 {
            return;
        }
        if let Some(prog) = self.programs.get_mut(&self.current_program) {
            if let Some(entry) = prog.uniforms.get_mut(location as usize) {
                if entry.glsl_type == GlslType::Sampler2D {
                    entry.tex_unit = x;
                    return;
                }
            }
        }
        self.write_uniform_bytes(location, &x.to_le_bytes());
    }

    pub fn uniform2i(&mut self, location: i32, x: i32, y: i32) {
        let mut bytes = [0u8; 8];
        bytes[0..4].copy_from_slice(&x.to_le_bytes());
        bytes[4..8].copy_from_slice(&y.to_le_bytes());
        self.write_uniform_bytes(location, &bytes);
    }

    pub fn uniform3i(&mut self, location: i32, x: i32, y: i32, z: i32) {
        let mut bytes = [0u8; 12];
        bytes[0..4].copy_from_slice(&x.to_le_bytes());
        bytes[4..8].copy_from_slice(&y.to_le_bytes());
        bytes[8..12].copy_from_slice(&z.to_le_bytes());
        self.write_uniform_bytes(location, &bytes);
    }

    pub fn uniform4i(&mut self, location: i32, x: i32, y: i32, z: i32, w: i32) {
        let mut bytes = [0u8; 16];
        bytes[0..4].copy_from_slice(&x.to_le_bytes());
        bytes[4..8].copy_from_slice(&y.to_le_bytes());
        bytes[8..12].copy_from_slice(&z.to_le_bytes());
        bytes[12..16].copy_from_slice(&w.to_le_bytes());
        self.write_uniform_bytes(location, &bytes);
    }

    pub fn uniform_matrix3fv(&mut self, location: i32, transpose: bool, data: &[f32]) {
        if data.len() < 9 {
            self.set_error(gl::INVALID_VALUE);
            return;
        }
        // HLSL column_major float3x3 stores 3 padded 16-byte columns (48 bytes total).
        let mut buf = [0u8; 48];
        for col in 0..3 {
            for row in 0..3 {
                let val = if transpose {
                    data[row * 3 + col]
                } else {
                    data[col * 3 + row]
                };
                let off = col * 16 + row * 4;
                buf[off..off + 4].copy_from_slice(&val.to_le_bytes());
            }
        }
        self.write_uniform_bytes(location, &buf);
    }

    pub fn uniform_matrix4fv(&mut self, location: i32, transpose: bool, data: &[f32]) {
        if data.len() < 16 {
            self.set_error(gl::INVALID_VALUE);
            return;
        }
        let mut buf = [0u8; 64];
        for col in 0..4 {
            for row in 0..4 {
                let val = if transpose {
                    data[row * 4 + col]
                } else {
                    data[col * 4 + row]
                };
                let off = col * 16 + row * 4;
                buf[off..off + 4].copy_from_slice(&val.to_le_bytes());
            }
        }
        self.write_uniform_bytes(location, &buf);
    }

    // ---- Textures ----

    pub fn create_texture(&mut self) -> u32 {
        let id = self.alloc_id();
        self.textures.insert(id, GlTexture::default());
        id
    }

    pub fn active_texture(&mut self, texture_unit: u32) {
        if texture_unit < gl::TEXTURE0 || (texture_unit - gl::TEXTURE0) as usize >= MAX_TEXTURE_UNITS {
            self.set_error(gl::INVALID_ENUM);
            return;
        }
        self.active_tex_unit = (texture_unit - gl::TEXTURE0) as usize;
    }

    pub fn bind_texture(&mut self, target: u32, texture: u32) {
        if target != gl::TEXTURE_2D && target != gl::TEXTURE_CUBE_MAP {
            self.set_error(gl::INVALID_ENUM);
            return;
        }
        if texture != 0 && !self.textures.contains_key(&texture) {
            self.set_error(gl::INVALID_OPERATION);
            return;
        }
        if target == gl::TEXTURE_2D {
            self.bound_textures_2d[self.active_tex_unit] = texture;
        }
    }

    pub fn tex_parameteri(&mut self, target: u32, pname: u32, param: i32) {
        if target != gl::TEXTURE_2D {
            self.set_error(gl::INVALID_ENUM);
            return;
        }
        let tex_id = self.bound_textures_2d[self.active_tex_unit];
        let Some(tex) = self.textures.get_mut(&tex_id) else {
            return;
        };
        let v = param as u32;
        match pname {
            gl::TEXTURE_MIN_FILTER => tex.min_filter = v,
            gl::TEXTURE_MAG_FILTER => tex.mag_filter = v,
            gl::TEXTURE_WRAP_S => tex.wrap_s = v,
            gl::TEXTURE_WRAP_T => tex.wrap_t = v,
            _ => self.set_error(gl::INVALID_ENUM),
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub fn tex_image_2d(
        &mut self,
        target: u32,
        level: i32,
        _internalformat: u32,
        width: u32,
        height: u32,
        border: i32,
        format: u32,
        type_: u32,
        pixels: Option<&[u8]>,
    ) {
        if target != gl::TEXTURE_2D {
            self.set_error(gl::INVALID_ENUM);
            return;
        }
        if level < 0 || border != 0 || width == 0 || height == 0 {
            self.set_error(gl::INVALID_VALUE);
            return;
        }
        if level > 0 {
            return;
        }
        if type_ != gl::UNSIGNED_BYTE {
            self.set_error(gl::INVALID_ENUM);
            return;
        }
        let tex_id = self.bound_textures_2d[self.active_tex_unit];
        if tex_id == 0 || !self.textures.contains_key(&tex_id) {
            self.set_error(gl::INVALID_OPERATION);
            return;
        }

        let Some(rgba) = unpack_texture_to_rgba(
            width,
            height,
            format,
            pixels,
            self.unpack_alignment,
            self.unpack_flip_y,
            self.unpack_premultiply_alpha,
        ) else {
            self.set_error(gl::INVALID_VALUE);
            return;
        };

        let desc = D3D11_TEXTURE2D_DESC {
            Width: width,
            Height: height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_R8G8B8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let init = D3D11_SUBRESOURCE_DATA {
            pSysMem: rgba.as_ptr() as *const c_void,
            SysMemPitch: width * 4,
            SysMemSlicePitch: 0,
        };
        let mut d3d_tex: Option<ID3D11Texture2D> = None;
        if unsafe { self.device.CreateTexture2D(&desc, Some(&init), Some(&mut d3d_tex)) }.is_err() {
            self.set_error(gl::OUT_OF_MEMORY);
            return;
        }
        let Some(d3d_tex) = d3d_tex else {
            self.set_error(gl::OUT_OF_MEMORY);
            return;
        };
        let mut srv: Option<ID3D11ShaderResourceView> = None;
        if unsafe { self.device.CreateShaderResourceView(&d3d_tex, None, Some(&mut srv)) }.is_err() {
            self.set_error(gl::OUT_OF_MEMORY);
            return;
        }
        if let Some(entry) = self.textures.get_mut(&tex_id) {
            entry.width = width;
            entry.height = height;
            entry._tex = Some(d3d_tex);
            entry.srv = srv;
        }
    }

    pub fn delete_texture(&mut self, texture: u32) {
        if texture == 0 {
            return;
        }
        self.textures.remove(&texture);
        for slot in &mut self.bound_textures_2d {
            if *slot == texture {
                *slot = 0;
            }
        }
    }

    // ---- Draw Calls ----

    fn get_or_create_blend_state(&mut self) -> Option<ID3D11BlendState> {
        let mut write_mask = 0u8;
        if self.color_mask[0] {
            write_mask |= 1;
        }
        if self.color_mask[1] {
            write_mask |= 2;
        }
        if self.color_mask[2] {
            write_mask |= 4;
        }
        if self.color_mask[3] {
            write_mask |= 8;
        }
        let key = BlendKey {
            enabled: self.blend_enabled,
            src_rgb: self.blend_src_rgb,
            dst_rgb: self.blend_dst_rgb,
            src_alpha: self.blend_src_alpha,
            dst_alpha: self.blend_dst_alpha,
            eq_rgb: self.blend_eq_rgb,
            eq_alpha: self.blend_eq_alpha,
            write_mask,
        };
        if let Some(cached) = self.blend_cache.get(&key) {
            return Some(cached.clone());
        }
        let mut desc = D3D11_BLEND_DESC::default();
        desc.RenderTarget[0] = D3D11_RENDER_TARGET_BLEND_DESC {
            BlendEnable: BOOL::from(key.enabled),
            SrcBlend: map_blend_factor(key.src_rgb).unwrap_or(D3D11_BLEND_ONE),
            DestBlend: map_blend_factor(key.dst_rgb).unwrap_or(D3D11_BLEND_ZERO),
            BlendOp: map_blend_op(key.eq_rgb).unwrap_or(D3D11_BLEND_OP_ADD),
            SrcBlendAlpha: map_alpha_blend_factor(key.src_alpha).unwrap_or(D3D11_BLEND_ONE),
            DestBlendAlpha: map_alpha_blend_factor(key.dst_alpha).unwrap_or(D3D11_BLEND_ZERO),
            BlendOpAlpha: map_blend_op(key.eq_alpha).unwrap_or(D3D11_BLEND_OP_ADD),
            RenderTargetWriteMask: key.write_mask,
        };
        let mut state: Option<ID3D11BlendState> = None;
        unsafe { self.device.CreateBlendState(&desc, Some(&mut state)) }.ok()?;
        let state = state?;
        self.blend_cache.insert(key, state.clone());
        Some(state)
    }

    fn get_or_create_depth_state(&mut self) -> Option<ID3D11DepthStencilState> {
        let key = DepthStencilKey {
            depth_test: self.depth_test,
            depth_write: self.depth_write,
            depth_func: self.depth_func,
        };
        if let Some(cached) = self.depth_cache.get(&key) {
            return Some(cached.clone());
        }
        let op = D3D11_DEPTH_STENCILOP_DESC {
            StencilFailOp: D3D11_STENCIL_OP_KEEP,
            StencilDepthFailOp: D3D11_STENCIL_OP_KEEP,
            StencilPassOp: D3D11_STENCIL_OP_KEEP,
            StencilFunc: D3D11_COMPARISON_ALWAYS,
        };
        let desc = D3D11_DEPTH_STENCIL_DESC {
            DepthEnable: BOOL::from(key.depth_test),
            DepthWriteMask: if key.depth_write {
                D3D11_DEPTH_WRITE_MASK_ALL
            } else {
                D3D11_DEPTH_WRITE_MASK_ZERO
            },
            DepthFunc: map_comparison_func(key.depth_func).unwrap_or(D3D11_COMPARISON_LESS),
            StencilEnable: BOOL(0),
            StencilReadMask: 0xFF,
            StencilWriteMask: 0xFF,
            FrontFace: op,
            BackFace: op,
        };
        let mut state: Option<ID3D11DepthStencilState> = None;
        unsafe { self.device.CreateDepthStencilState(&desc, Some(&mut state)) }.ok()?;
        let state = state?;
        self.depth_cache.insert(key, state.clone());
        Some(state)
    }

    fn get_or_create_raster_state(&mut self) -> Option<ID3D11RasterizerState> {
        let key = RasterizerKey {
            cull_enabled: self.cull_enabled,
            cull_mode: self.cull_mode,
            front_face: self.front_face,
            scissor_enabled: self.scissor_enabled,
        };
        if let Some(cached) = self.raster_cache.get(&key) {
            return Some(cached.clone());
        }
        let cull: D3D11_CULL_MODE = if !key.cull_enabled {
            D3D11_CULL_NONE
        } else {
            match key.cull_mode {
                gl::FRONT => D3D11_CULL_FRONT,
                gl::BACK => D3D11_CULL_BACK,
                _ => D3D11_CULL_NONE,
            }
        };
        let desc = D3D11_RASTERIZER_DESC {
            FillMode: D3D11_FILL_SOLID,
            CullMode: cull,
            FrontCounterClockwise: BOOL::from(key.front_face == gl::CCW),
            DepthBias: 0,
            DepthBiasClamp: 0.0,
            SlopeScaledDepthBias: 0.0,
            DepthClipEnable: BOOL(1),
            ScissorEnable: BOOL::from(key.scissor_enabled),
            MultisampleEnable: BOOL(0),
            AntialiasedLineEnable: BOOL(0),
        };
        let mut state: Option<ID3D11RasterizerState> = None;
        unsafe { self.device.CreateRasterizerState(&desc, Some(&mut state)) }.ok()?;
        let state = state?;
        self.raster_cache.insert(key, state.clone());
        Some(state)
    }

    fn get_or_create_sampler(&mut self, key: SamplerKey) -> Option<ID3D11SamplerState> {
        if let Some(cached) = self.sampler_cache.get(&key) {
            return Some(cached.clone());
        }
        let min_linear = matches!(
            key.min_filter,
            gl::LINEAR | gl::LINEAR_MIPMAP_NEAREST | gl::LINEAR_MIPMAP_LINEAR
        );
        let mag_linear = key.mag_filter == gl::LINEAR;
        let filter: D3D11_FILTER = match (min_linear, mag_linear) {
            (true, true) => D3D11_FILTER_MIN_MAG_MIP_LINEAR,
            (true, false) => D3D11_FILTER_MIN_LINEAR_MAG_MIP_POINT,
            (false, true) => D3D11_FILTER_MIN_POINT_MAG_LINEAR_MIP_POINT,
            (false, false) => D3D11_FILTER_MIN_MAG_MIP_POINT,
        };
        let desc = D3D11_SAMPLER_DESC {
            Filter: filter,
            AddressU: map_tex_address(key.wrap_s),
            AddressV: map_tex_address(key.wrap_t),
            AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
            MipLODBias: 0.0,
            MaxAnisotropy: 1,
            ComparisonFunc: D3D11_COMPARISON_NEVER,
            BorderColor: [0.0; 4],
            MinLOD: 0.0,
            MaxLOD: D3D11_FLOAT32_MAX,
        };
        let mut sampler: Option<ID3D11SamplerState> = None;
        unsafe { self.device.CreateSamplerState(&desc, Some(&mut sampler)) }.ok()?;
        let sampler = sampler?;
        self.sampler_cache.insert(key, sampler.clone());
        Some(sampler)
    }

    fn upload_scratch_indices(&mut self, bytes: &[u8]) -> Option<ID3D11Buffer> {
        let needed = (bytes.len() as u32).max(4);
        let needs_alloc = self.scratch_index_buf.is_none() || self.scratch_index_cap < needed;
        if needs_alloc {
            let cap = needed.next_power_of_two().max(64);
            let buf =
                create_d3d_buffer(&self.device, cap, D3D11_BIND_INDEX_BUFFER.0 as u32, None).ok()?;
            self.scratch_index_buf = Some(buf);
            self.scratch_index_cap = cap;
        }
        let buf = self.scratch_index_buf.clone()?;
        let mut padded = vec![0u8; self.scratch_index_cap as usize];
        padded[..bytes.len()].copy_from_slice(bytes);
        unsafe {
            self.ctx
                .UpdateSubresource(&buf, 0, None, padded.as_ptr() as *const c_void, 0, 0);
        }
        Some(buf)
    }

    fn prepare_draw(&mut self) -> bool {
        if self.current_program == 0 {
            self.set_error(gl::INVALID_OPERATION);
            return false;
        }
        if self.cull_enabled && self.cull_mode == gl::FRONT_AND_BACK {
            return false;
        }

        let Some(blend_state) = self.get_or_create_blend_state() else {
            return false;
        };
        let Some(depth_state) = self.get_or_create_depth_state() else {
            return false;
        };
        let Some(raster_state) = self.get_or_create_raster_state() else {
            return false;
        };

        let vao = match self.vaos.get(&self.bound_vao) {
            Some(v) => v.clone(),
            None => VaoState::default(),
        };

        // Gather sampler bindings before borrowing program mutably.
        let sampler_specs: Vec<(u32, i32)> = {
            let Some(prog) = self.programs.get(&self.current_program) else {
                self.set_error(gl::INVALID_OPERATION);
                return false;
            };
            if !prog.linked {
                self.set_error(gl::INVALID_OPERATION);
                return false;
            }
            prog.uniforms
                .iter()
                .filter_map(|u| u.sampler_slot.map(|slot| (slot, u.tex_unit)))
                .collect()
        };

        let mut bound_srvs: [Option<ID3D11ShaderResourceView>; MAX_TEXTURE_UNITS] =
            std::array::from_fn(|_| None);
        let mut bound_samplers: [Option<ID3D11SamplerState>; MAX_TEXTURE_UNITS] =
            std::array::from_fn(|_| None);
        let mut max_tex_slot = 0usize;
        for (slot, unit) in sampler_specs {
            let s_idx = slot as usize;
            if s_idx >= MAX_TEXTURE_UNITS {
                continue;
            }
            max_tex_slot = max_tex_slot.max(s_idx + 1);
            let tex_id = if unit >= 0 && (unit as usize) < MAX_TEXTURE_UNITS {
                self.bound_textures_2d[unit as usize]
            } else {
                0
            };
            let (srv, samp_key) = if let Some(t) = self.textures.get(&tex_id) {
                (
                    t.srv.clone().unwrap_or_else(|| self.fallback_srv.clone()),
                    SamplerKey {
                        min_filter: t.min_filter,
                        mag_filter: t.mag_filter,
                        wrap_s: t.wrap_s,
                        wrap_t: t.wrap_t,
                    },
                )
            } else {
                (
                    self.fallback_srv.clone(),
                    SamplerKey {
                        min_filter: gl::LINEAR,
                        mag_filter: gl::LINEAR,
                        wrap_s: gl::CLAMP_TO_EDGE,
                        wrap_t: gl::CLAMP_TO_EDGE,
                    },
                )
            };
            bound_srvs[s_idx] = Some(srv);
            bound_samplers[s_idx] = self.get_or_create_sampler(samp_key);
        }

        // Resolve InputLayout & vertex buffer bindings.
        let mut vb_bufs: [Option<ID3D11Buffer>; MAX_VERTEX_ATTRIBS] =
            std::array::from_fn(|_| None);
        let mut vb_strides = [0u32; MAX_VERTEX_ATTRIBS];
        let mut vb_offsets = [0u32; MAX_VERTEX_ATTRIBS];
        let mut max_vb_slot = 0usize;

        let (vs, ps, input_layout, vs_cb, ps_cb) = {
            let Some(prog) = self.programs.get_mut(&self.current_program) else {
                return false;
            };

            if prog.vs_cb_dirty {
                if let Some(ref cb) = prog.vs_cb_gpu {
                    unsafe {
                        self.ctx.UpdateSubresource(
                            cb,
                            0,
                            None,
                            prog.vs_cb_cpu.as_ptr() as *const c_void,
                            0,
                            0,
                        );
                    }
                }
                prog.vs_cb_dirty = false;
            }
            if prog.ps_cb_dirty {
                if let Some(ref cb) = prog.ps_cb_gpu {
                    unsafe {
                        self.ctx.UpdateSubresource(
                            cb,
                            0,
                            None,
                            prog.ps_cb_cpu.as_ptr() as *const c_void,
                            0,
                            0,
                        );
                    }
                }
                prog.ps_cb_dirty = false;
            }

            let mut layout_key = Vec::with_capacity(prog.attribs.len());
            let mut descs = Vec::with_capacity(prog.attribs.len());

            for attr in &prog.attribs {
                let loc = attr.location as usize;
                if loc >= MAX_VERTEX_ATTRIBS {
                    continue;
                }
                max_vb_slot = max_vb_slot.max(loc + 1);
                let va = vao.attribs[loc];
                let (fmt, vb, stride, offset) = if va.enabled && va.buffer != 0 {
                    let dxgi_fmt = map_attrib_dxgi_format(va.size, va.type_, va.normalized)
                        .unwrap_or_else(|| attr.glsl_type.default_dxgi_format());
                    let comp_bytes = attrib_component_bytes(va.type_).unwrap_or(4);
                    let eff_stride = if va.stride == 0 {
                        (va.size as u32) * comp_bytes
                    } else {
                        va.stride as u32
                    };
                    let gpu_buf = self
                        .buffers
                        .get(&va.buffer)
                        .and_then(|b| b.gpu.clone())
                        .unwrap_or_else(|| self.default_vertex_buf.clone());
                    (dxgi_fmt, gpu_buf, eff_stride, va.offset as u32)
                } else {
                    (
                        DXGI_FORMAT_R32G32B32A32_FLOAT,
                        self.default_vertex_buf.clone(),
                        0,
                        0,
                    )
                };
                vb_bufs[loc] = Some(vb);
                vb_strides[loc] = stride;
                vb_offsets[loc] = offset;
                layout_key.push((attr.location, fmt.0));
                descs.push(D3D11_INPUT_ELEMENT_DESC {
                    SemanticName: PCSTR(b"TEXCOORD\0".as_ptr()),
                    SemanticIndex: attr.location,
                    Format: fmt,
                    InputSlot: attr.location,
                    AlignedByteOffset: 0,
                    InputSlotClass: D3D11_INPUT_PER_VERTEX_DATA,
                    InstanceDataStepRate: 0,
                });
            }

            let layout = if descs.is_empty() {
                None
            } else if let Some(cached) = prog.input_layouts.get(&layout_key) {
                Some(cached.clone())
            } else {
                let mut created: Option<ID3D11InputLayout> = None;
                if unsafe {
                    self.device
                        .CreateInputLayout(&descs, &prog.vs_bytecode, Some(&mut created))
                }
                .is_err()
                {
                    return false;
                }
                if let Some(l) = created {
                    prog.input_layouts.insert(layout_key, l.clone());
                    Some(l)
                } else {
                    return false;
                }
            };

            let (Some(vs), Some(ps)) = (prog.vs.clone(), prog.ps.clone()) else {
                return false;
            };
            (vs, ps, layout, prog.vs_cb_gpu.clone(), prog.ps_cb_gpu.clone())
        };

        let (vx, vy, vw, vh) = self.viewport;
        let d3d_vp = D3D11_VIEWPORT {
            TopLeftX: vx as f32,
            TopLeftY: (self.height as i32 - vy - vh) as f32,
            Width: vw as f32,
            Height: vh as f32,
            MinDepth: self.depth_range.0,
            MaxDepth: self.depth_range.1,
        };
        let (sx, sy, sw, sh) = self.scissor;
        let left = sx.max(0);
        let right = (sx + sw).max(left);
        let top = (self.height as i32 - sy - sh).max(0);
        let bottom = (self.height as i32 - sy).max(top);
        let scissor_rect = RECT {
            left,
            top,
            right,
            bottom,
        };

        unsafe {
            self.ctx
                .OMSetRenderTargets(Some(&[Some(self.targets.rtv.clone())]), &self.targets.dsv);
            self.ctx.RSSetViewports(Some(&[d3d_vp]));
            if self.scissor_enabled {
                self.ctx.RSSetScissorRects(Some(&[scissor_rect]));
            }
            self.ctx.RSSetState(&raster_state);
            self.ctx
                .OMSetBlendState(&blend_state, Some(&self.blend_color), 0xFFFF_FFFF);
            self.ctx.OMSetDepthStencilState(&depth_state, 0);

            self.ctx.IASetInputLayout(input_layout.as_ref());
            if max_vb_slot > 0 {
                self.ctx.IASetVertexBuffers(
                    0,
                    max_vb_slot as u32,
                    Some(vb_bufs.as_ptr()),
                    Some(vb_strides.as_ptr()),
                    Some(vb_offsets.as_ptr()),
                );
            }

            self.ctx.VSSetShader(&vs, None);
            self.ctx.PSSetShader(&ps, None);
            if let Some(cb) = vs_cb {
                self.ctx.VSSetConstantBuffers(0, Some(&[Some(cb)]));
            }
            if let Some(cb) = ps_cb {
                self.ctx.PSSetConstantBuffers(0, Some(&[Some(cb)]));
            }
            if max_tex_slot > 0 {
                self.ctx
                    .PSSetShaderResources(0, Some(&bound_srvs[..max_tex_slot]));
                self.ctx
                    .PSSetSamplers(0, Some(&bound_samplers[..max_tex_slot]));
            }
        }
        true
    }

    pub fn draw_arrays(&mut self, mode: u32, first: i32, count: i32) {
        if first < 0 || count < 0 {
            self.set_error(gl::INVALID_VALUE);
            return;
        }
        if count == 0 {
            return;
        }
        if !self.prepare_draw() {
            return;
        }

        match mode {
            gl::TRIANGLE_FAN => {
                if count < 3 {
                    return;
                }
                let f = first as u32;
                let c = count as u32;
                let mut indices = Vec::with_capacity(((c - 2) * 3) as usize);
                for i in 1..(c - 1) {
                    indices.push(f);
                    indices.push(f + i);
                    indices.push(f + i + 1);
                }
                let bytes = unsafe {
                    std::slice::from_raw_parts(indices.as_ptr() as *const u8, indices.len() * 4)
                };
                if let Some(ib) = self.upload_scratch_indices(bytes) {
                    unsafe {
                        self.ctx
                            .IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
                        self.ctx.IASetIndexBuffer(&ib, DXGI_FORMAT_R32_UINT, 0);
                        self.ctx.DrawIndexed(indices.len() as u32, 0, 0);
                    }
                }
            }
            gl::LINE_LOOP => {
                if count < 2 {
                    return;
                }
                let f = first as u32;
                let c = count as u32;
                let mut indices = Vec::with_capacity((c + 1) as usize);
                for i in 0..c {
                    indices.push(f + i);
                }
                indices.push(f);
                let bytes = unsafe {
                    std::slice::from_raw_parts(indices.as_ptr() as *const u8, indices.len() * 4)
                };
                if let Some(ib) = self.upload_scratch_indices(bytes) {
                    unsafe {
                        self.ctx
                            .IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_LINESTRIP);
                        self.ctx.IASetIndexBuffer(&ib, DXGI_FORMAT_R32_UINT, 0);
                        self.ctx.DrawIndexed(indices.len() as u32, 0, 0);
                    }
                }
            }
            other => {
                let Some(topo) = map_primitive_topology(other) else {
                    self.set_error(gl::INVALID_ENUM);
                    return;
                };
                unsafe {
                    self.ctx.IASetPrimitiveTopology(topo);
                    self.ctx.Draw(count as u32, first as u32);
                }
            }
        }
    }

    pub fn draw_elements(&mut self, mode: u32, count: i32, type_: u32, offset: usize) {
        if count < 0 {
            self.set_error(gl::INVALID_VALUE);
            return;
        }
        if count == 0 {
            return;
        }
        if !matches!(
            type_,
            gl::UNSIGNED_BYTE | gl::UNSIGNED_SHORT | gl::UNSIGNED_INT
        ) {
            self.set_error(gl::INVALID_ENUM);
            return;
        }
        let ib_id = self
            .vaos
            .get(&self.bound_vao)
            .map_or(0, |v| v.element_array_buffer);
        if ib_id == 0 {
            self.set_error(gl::INVALID_OPERATION);
            return;
        }
        if !self.prepare_draw() {
            return;
        }

        let needs_cpu_expand =
            matches!(mode, gl::TRIANGLE_FAN | gl::LINE_LOOP) || type_ == gl::UNSIGNED_BYTE;
        if needs_cpu_expand {
            let raw_indices = match self.read_cpu_indices(ib_id, count as usize, type_, offset) {
                Some(v) => v,
                None => {
                    self.set_error(gl::INVALID_OPERATION);
                    return;
                }
            };
            let (topo, expanded): (D3D_PRIMITIVE_TOPOLOGY, Vec<u32>) = match mode {
                gl::TRIANGLE_FAN => {
                    if raw_indices.len() < 3 {
                        return;
                    }
                    let mut out = Vec::with_capacity((raw_indices.len() - 2) * 3);
                    for i in 1..(raw_indices.len() - 1) {
                        out.push(raw_indices[0]);
                        out.push(raw_indices[i]);
                        out.push(raw_indices[i + 1]);
                    }
                    (D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST, out)
                }
                gl::LINE_LOOP => {
                    if raw_indices.len() < 2 {
                        return;
                    }
                    let mut out = raw_indices;
                    out.push(out[0]);
                    (D3D_PRIMITIVE_TOPOLOGY_LINESTRIP, out)
                }
                other => {
                    let Some(t) = map_primitive_topology(other) else {
                        self.set_error(gl::INVALID_ENUM);
                        return;
                    };
                    (t, raw_indices)
                }
            };
            let bytes = unsafe {
                std::slice::from_raw_parts(expanded.as_ptr() as *const u8, expanded.len() * 4)
            };
            if let Some(ib) = self.upload_scratch_indices(bytes) {
                unsafe {
                    self.ctx.IASetPrimitiveTopology(topo);
                    self.ctx.IASetIndexBuffer(&ib, DXGI_FORMAT_R32_UINT, 0);
                    self.ctx.DrawIndexed(expanded.len() as u32, 0, 0);
                }
            }
            return;
        }

        let Some(topo) = map_primitive_topology(mode) else {
            self.set_error(gl::INVALID_ENUM);
            return;
        };
        let (dxgi_fmt, elem_bytes) = if type_ == gl::UNSIGNED_SHORT {
            (DXGI_FORMAT_R16_UINT, 2usize)
        } else {
            (DXGI_FORMAT_R32_UINT, 4usize)
        };
        if offset % elem_bytes != 0 {
            self.set_error(gl::INVALID_OPERATION);
            return;
        }
        let Some(gpu_ib) = self.buffers.get(&ib_id).and_then(|b| b.gpu.clone()) else {
            self.set_error(gl::INVALID_OPERATION);
            return;
        };
        let start_idx = (offset / elem_bytes) as u32;
        unsafe {
            self.ctx.IASetPrimitiveTopology(topo);
            self.ctx.IASetIndexBuffer(&gpu_ib, dxgi_fmt, 0);
            self.ctx.DrawIndexed(count as u32, start_idx, 0);
        }
    }

    fn read_cpu_indices(
        &self,
        ib_id: u32,
        count: usize,
        type_: u32,
        offset: usize,
    ) -> Option<Vec<u32>> {
        let data = &self.buffers.get(&ib_id)?.data;
        let stride = match type_ {
            gl::UNSIGNED_BYTE => 1usize,
            gl::UNSIGNED_SHORT => 2usize,
            gl::UNSIGNED_INT => 4usize,
            _ => return None,
        };
        let end = offset.checked_add(count.checked_mul(stride)?)?;
        if end > data.len() {
            return None;
        }
        let mut out = Vec::with_capacity(count);
        for i in 0..count {
            let p = offset + i * stride;
            let idx = match type_ {
                gl::UNSIGNED_BYTE => data[p] as u32,
                gl::UNSIGNED_SHORT => u16::from_le_bytes([data[p], data[p + 1]]) as u32,
                gl::UNSIGNED_INT => {
                    u32::from_le_bytes([data[p], data[p + 1], data[p + 2], data[p + 3]])
                }
                _ => unreachable!(),
            };
            out.push(idx);
        }
        Some(out)
    }

    // ---- GPU Readback ----

    fn with_mapped_staging<F: FnOnce(&[u8], usize)>(&mut self, f: F) {
        unsafe {
            self.ctx
                .OMSetRenderTargets(None, None::<&ID3D11DepthStencilView>);
            self.ctx
                .CopyResource(&self.targets.staging_tex, &self.targets.color_tex);
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            if self
                .ctx
                .Map(
                    &self.targets.staging_tex,
                    0,
                    D3D11_MAP_READ,
                    0,
                    Some(&mut mapped),
                )
                .is_ok()
            {
                if !mapped.pData.is_null() {
                    let pitch = mapped.RowPitch as usize;
                    let total = pitch.saturating_mul(self.height as usize);
                    let slice = std::slice::from_raw_parts(mapped.pData as *const u8, total);
                    f(slice, pitch);
                }
                self.ctx.Unmap(&self.targets.staging_tex, 0);
            }
        }
    }

    /// Reads pixels in WebGL bottom-left origin RGBA byte order (`[r, g, b, a, ...]`).
    pub fn read_pixels(&mut self, x: i32, y: i32, width: u32, height: u32) -> Vec<u8> {
        let mut out = vec![0u8; (width as usize) * (height as usize) * 4];
        if width == 0 || height == 0 {
            return out;
        }
        let fb_w = self.width as i32;
        let fb_h = self.height as i32;
        self.with_mapped_staging(|src, pitch| {
            for row in 0..height as i32 {
                let gl_y = y + row;
                if gl_y < 0 || gl_y >= fb_h {
                    continue;
                }
                let d3d_y = (fb_h - 1 - gl_y) as usize;
                let src_row = d3d_y * pitch;
                for col in 0..width as i32 {
                    let gl_x = x + col;
                    if gl_x < 0 || gl_x >= fb_w {
                        continue;
                    }
                    let sp = src_row + (gl_x as usize) * 4;
                    let dp = ((row as usize) * (width as usize) + (col as usize)) * 4;
                    // Staging texture is BGRA; WebGL readPixels returns RGBA.
                    out[dp] = src[sp + 2];
                    out[dp + 1] = src[sp + 1];
                    out[dp + 2] = src[sp];
                    out[dp + 3] = src[sp + 3];
                }
            }
        });
        out
    }

    /// Copies the GPU render target into Madify's `CanvasBuffer` (top-down premultiplied `0xAARRGGBB` PBGRA).
    pub fn readback_to_canvas_buffer(&mut self, buf: &mut CanvasBuffer) {
        let w = self.width;
        let h = self.height;
        if buf.width != w || buf.height != h || buf.pixels.len() != (w as usize) * (h as usize) {
            buf.width = w;
            buf.height = h;
            buf.pixels.resize((w as usize) * (h as usize), 0);
        }
        self.with_mapped_staging(|src, pitch| {
            let uw = w as usize;
            for row in 0..h as usize {
                let src_row = row * pitch;
                let dst_row = row * uw;
                for col in 0..uw {
                    let sp = src_row + col * 4;
                    let b = src[sp] as u32;
                    let g = src[sp + 1] as u32;
                    let r = src[sp + 2] as u32;
                    let a = src[sp + 3] as u32;
                    buf.pixels[dst_row + col] = if a == 255 {
                        (255u32 << 24) | (r << 16) | (g << 8) | b
                    } else if a == 0 {
                        0
                    } else {
                        let pr = (r * a + 127) / 255;
                        let pg = (g * a + 127) / 255;
                        let pb = (b * a + 127) / 255;
                        (a << 24) | (pr << 16) | (pg << 8) | pb
                    };
                }
            }
        });
    }
}

impl Drop for WebGlContext {
    fn drop(&mut self) {
        unsafe {
            self.ctx
                .OMSetRenderTargets(None, None::<&ID3D11DepthStencilView>);
            let empty_srvs: [Option<ID3D11ShaderResourceView>; MAX_TEXTURE_UNITS] =
                std::array::from_fn(|_| None);
            self.ctx.PSSetShaderResources(0, Some(&empty_srvs));
            self.ctx.Flush();
        }
    }
}

// ============================================================================
// Enum & Format Mapping Helpers
// ============================================================================

fn attrib_component_bytes(type_: u32) -> Option<u32> {
    match type_ {
        gl::BYTE | gl::UNSIGNED_BYTE => Some(1),
        gl::SHORT | gl::UNSIGNED_SHORT => Some(2),
        gl::INT | gl::UNSIGNED_INT | gl::FLOAT => Some(4),
        _ => None,
    }
}

fn map_attrib_dxgi_format(size: i32, type_: u32, normalized: bool) -> Option<DXGI_FORMAT> {
    match (type_, size, normalized) {
        (gl::FLOAT, 1, _) => Some(DXGI_FORMAT_R32_FLOAT),
        (gl::FLOAT, 2, _) => Some(DXGI_FORMAT_R32G32_FLOAT),
        (gl::FLOAT, 3, _) => Some(DXGI_FORMAT_R32G32B32_FLOAT),
        (gl::FLOAT, 4, _) => Some(DXGI_FORMAT_R32G32B32A32_FLOAT),
        (gl::UNSIGNED_BYTE, 1, true) => Some(DXGI_FORMAT_R8_UNORM),
        (gl::UNSIGNED_BYTE, 2, true) => Some(DXGI_FORMAT_R8G8_UNORM),
        (gl::UNSIGNED_BYTE, 4, true) => Some(DXGI_FORMAT_R8G8B8A8_UNORM),
        (gl::UNSIGNED_BYTE, 1, false) => Some(DXGI_FORMAT_R8_UINT),
        (gl::UNSIGNED_BYTE, 2, false) => Some(DXGI_FORMAT_R8G8_UINT),
        (gl::UNSIGNED_BYTE, 4, false) => Some(DXGI_FORMAT_R8G8B8A8_UINT),
        (gl::BYTE, 1, true) => Some(DXGI_FORMAT_R8_SNORM),
        (gl::BYTE, 2, true) => Some(DXGI_FORMAT_R8G8_SNORM),
        (gl::BYTE, 4, true) => Some(DXGI_FORMAT_R8G8B8A8_SNORM),
        (gl::BYTE, 1, false) => Some(DXGI_FORMAT_R8_SINT),
        (gl::BYTE, 2, false) => Some(DXGI_FORMAT_R8G8_SINT),
        (gl::BYTE, 4, false) => Some(DXGI_FORMAT_R8G8B8A8_SINT),
        (gl::UNSIGNED_SHORT, 1, true) => Some(DXGI_FORMAT_R16_UNORM),
        (gl::UNSIGNED_SHORT, 2, true) => Some(DXGI_FORMAT_R16G16_UNORM),
        (gl::UNSIGNED_SHORT, 4, true) => Some(DXGI_FORMAT_R16G16B16A16_UNORM),
        (gl::UNSIGNED_SHORT, 1, false) => Some(DXGI_FORMAT_R16_UINT),
        (gl::UNSIGNED_SHORT, 2, false) => Some(DXGI_FORMAT_R16G16_UINT),
        (gl::UNSIGNED_SHORT, 4, false) => Some(DXGI_FORMAT_R16G16B16A16_UINT),
        (gl::SHORT, 1, true) => Some(DXGI_FORMAT_R16_SNORM),
        (gl::SHORT, 2, true) => Some(DXGI_FORMAT_R16G16_SNORM),
        (gl::SHORT, 4, true) => Some(DXGI_FORMAT_R16G16B16A16_SNORM),
        (gl::SHORT, 1, false) => Some(DXGI_FORMAT_R16_SINT),
        (gl::SHORT, 2, false) => Some(DXGI_FORMAT_R16G16_SINT),
        (gl::SHORT, 4, false) => Some(DXGI_FORMAT_R16G16B16A16_SINT),
        (gl::INT, 1, _) => Some(DXGI_FORMAT_R32_SINT),
        (gl::INT, 2, _) => Some(DXGI_FORMAT_R32G32_SINT),
        (gl::INT, 3, _) => Some(DXGI_FORMAT_R32G32B32_SINT),
        (gl::INT, 4, _) => Some(DXGI_FORMAT_R32G32B32A32_SINT),
        (gl::UNSIGNED_INT, 1, _) => Some(DXGI_FORMAT_R32_UINT),
        (gl::UNSIGNED_INT, 2, _) => Some(DXGI_FORMAT_R32G32_UINT),
        (gl::UNSIGNED_INT, 3, _) => Some(DXGI_FORMAT_R32G32B32_UINT),
        (gl::UNSIGNED_INT, 4, _) => Some(DXGI_FORMAT_R32G32B32A32_UINT),
        _ => None,
    }
}

fn map_primitive_topology(mode: u32) -> Option<D3D_PRIMITIVE_TOPOLOGY> {
    match mode {
        gl::POINTS => Some(D3D_PRIMITIVE_TOPOLOGY_POINTLIST),
        gl::LINES => Some(D3D_PRIMITIVE_TOPOLOGY_LINELIST),
        gl::LINE_STRIP => Some(D3D_PRIMITIVE_TOPOLOGY_LINESTRIP),
        gl::TRIANGLES => Some(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST),
        gl::TRIANGLE_STRIP => Some(D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP),
        _ => None,
    }
}

fn map_blend_factor(f: u32) -> Option<D3D11_BLEND> {
    match f {
        gl::ZERO => Some(D3D11_BLEND_ZERO),
        gl::ONE => Some(D3D11_BLEND_ONE),
        gl::SRC_COLOR => Some(D3D11_BLEND_SRC_COLOR),
        gl::ONE_MINUS_SRC_COLOR => Some(D3D11_BLEND_INV_SRC_COLOR),
        gl::SRC_ALPHA => Some(D3D11_BLEND_SRC_ALPHA),
        gl::ONE_MINUS_SRC_ALPHA => Some(D3D11_BLEND_INV_SRC_ALPHA),
        gl::DST_ALPHA => Some(D3D11_BLEND_DEST_ALPHA),
        gl::ONE_MINUS_DST_ALPHA => Some(D3D11_BLEND_INV_DEST_ALPHA),
        gl::DST_COLOR => Some(D3D11_BLEND_DEST_COLOR),
        gl::ONE_MINUS_DST_COLOR => Some(D3D11_BLEND_INV_DEST_COLOR),
        gl::SRC_ALPHA_SATURATE => Some(D3D11_BLEND_SRC_ALPHA_SAT),
        gl::CONSTANT_COLOR | gl::CONSTANT_ALPHA => Some(D3D11_BLEND_BLEND_FACTOR),
        gl::ONE_MINUS_CONSTANT_COLOR | gl::ONE_MINUS_CONSTANT_ALPHA => {
            Some(D3D11_BLEND_INV_BLEND_FACTOR)
        }
        _ => None,
    }
}

fn map_alpha_blend_factor(f: u32) -> Option<D3D11_BLEND> {
    // D3D11 forbids *_COLOR blend factors in SrcBlendAlpha / DestBlendAlpha.
    match f {
        gl::SRC_COLOR => Some(D3D11_BLEND_SRC_ALPHA),
        gl::ONE_MINUS_SRC_COLOR => Some(D3D11_BLEND_INV_SRC_ALPHA),
        gl::DST_COLOR => Some(D3D11_BLEND_DEST_ALPHA),
        gl::ONE_MINUS_DST_COLOR => Some(D3D11_BLEND_INV_DEST_ALPHA),
        other => map_blend_factor(other),
    }
}

fn map_blend_op(op: u32) -> Option<D3D11_BLEND_OP> {
    match op {
        gl::FUNC_ADD => Some(D3D11_BLEND_OP_ADD),
        gl::FUNC_SUBTRACT => Some(D3D11_BLEND_OP_SUBTRACT),
        gl::FUNC_REVERSE_SUBTRACT => Some(D3D11_BLEND_OP_REV_SUBTRACT),
        gl::MIN => Some(D3D11_BLEND_OP_MIN),
        gl::MAX => Some(D3D11_BLEND_OP_MAX),
        _ => None,
    }
}

fn map_comparison_func(f: u32) -> Option<D3D11_COMPARISON_FUNC> {
    match f {
        gl::NEVER => Some(D3D11_COMPARISON_NEVER),
        gl::LESS => Some(D3D11_COMPARISON_LESS),
        gl::EQUAL => Some(D3D11_COMPARISON_EQUAL),
        gl::LEQUAL => Some(D3D11_COMPARISON_LESS_EQUAL),
        gl::GREATER => Some(D3D11_COMPARISON_GREATER),
        gl::NOTEQUAL => Some(D3D11_COMPARISON_NOT_EQUAL),
        gl::GEQUAL => Some(D3D11_COMPARISON_GREATER_EQUAL),
        gl::ALWAYS => Some(D3D11_COMPARISON_ALWAYS),
        _ => None,
    }
}

fn map_tex_address(wrap: u32) -> D3D11_TEXTURE_ADDRESS_MODE {
    match wrap {
        gl::CLAMP_TO_EDGE => D3D11_TEXTURE_ADDRESS_CLAMP,
        gl::MIRRORED_REPEAT => D3D11_TEXTURE_ADDRESS_MIRROR,
        _ => D3D11_TEXTURE_ADDRESS_WRAP,
    }
}

fn unpack_texture_to_rgba(
    width: u32,
    height: u32,
    format: u32,
    pixels: Option<&[u8]>,
    alignment: u32,
    flip_y: bool,
    premultiply: bool,
) -> Option<Vec<u8>> {
    let w = width as usize;
    let h = height as usize;
    let mut out = vec![0u8; w.checked_mul(h)?.checked_mul(4)?];
    let Some(src) = pixels else {
        return Some(out);
    };
    let bpp = match format {
        gl::RGBA | gl::RGBA8 => 4usize,
        gl::RGB | gl::RGB8 => 3usize,
        gl::LUMINANCE_ALPHA | gl::RG => 2usize,
        gl::LUMINANCE | gl::ALPHA | gl::RED => 1usize,
        _ => return None,
    };
    let align = (alignment as usize).max(1);
    let raw_row = w.checked_mul(bpp)?;
    let src_stride = (raw_row + align - 1) / align * align;
    let min_bytes = if h == 0 {
        0
    } else {
        (h - 1).checked_mul(src_stride)?.checked_add(raw_row)?
    };
    if src.len() < min_bytes {
        return None;
    }

    for row in 0..h {
        let src_row = if flip_y { (h - 1 - row) * src_stride } else { row * src_stride };
        let dst_row = row * w * 4;
        for col in 0..w {
            let sp = src_row + col * bpp;
            let dp = dst_row + col * 4;
            let (mut r, mut g, mut b, a) = match format {
                gl::RGBA | gl::RGBA8 => (src[sp], src[sp + 1], src[sp + 2], src[sp + 3]),
                gl::RGB | gl::RGB8 => (src[sp], src[sp + 1], src[sp + 2], 255),
                gl::LUMINANCE_ALPHA => (src[sp], src[sp], src[sp], src[sp + 1]),
                gl::RG => (src[sp], src[sp + 1], 0, 255),
                gl::LUMINANCE => (src[sp], src[sp], src[sp], 255),
                gl::RED => (src[sp], 0, 0, 255),
                gl::ALPHA => (0, 0, 0, src[sp]),
                _ => unreachable!(),
            };
            if premultiply && a < 255 {
                let a32 = a as u32;
                r = ((r as u32 * a32 + 127) / 255) as u8;
                g = ((g as u32 * a32 + 127) / 255) as u8;
                b = ((b as u32 * a32 + 127) / 255) as u8;
            }
            out[dp] = r;
            out[dp + 1] = g;
            out[dp + 2] = b;
            out[dp + 3] = a;
        }
    }
    Some(out)
}

// ============================================================================
// Unit Tests
// ============================================================================

#[cfg(test)]
mod tests {
    use super::*;

    fn f32_slice_as_bytes(v: &[f32]) -> &[u8] {
        unsafe { std::slice::from_raw_parts(v.as_ptr() as *const u8, std::mem::size_of_val(v)) }
    }

    fn u16_slice_as_bytes(v: &[u16]) -> &[u8] {
        unsafe { std::slice::from_raw_parts(v.as_ptr() as *const u8, std::mem::size_of_val(v)) }
    }

    fn build_program(gl_ctx: &mut WebGlContext, vs_src: &str, fs_src: &str) -> u32 {
        let vs = gl_ctx.create_shader(gl::VERTEX_SHADER);
        gl_ctx.shader_source(vs, vs_src);
        gl_ctx.compile_shader(vs);
        assert_eq!(
            gl_ctx.get_shader_parameter(vs, gl::COMPILE_STATUS),
            1,
            "VS compile log: {}",
            gl_ctx.get_shader_info_log(vs)
        );

        let fs = gl_ctx.create_shader(gl::FRAGMENT_SHADER);
        gl_ctx.shader_source(fs, fs_src);
        gl_ctx.compile_shader(fs);
        assert_eq!(
            gl_ctx.get_shader_parameter(fs, gl::COMPILE_STATUS),
            1,
            "FS compile log: {}",
            gl_ctx.get_shader_info_log(fs)
        );

        let prog = gl_ctx.create_program();
        gl_ctx.attach_shader(prog, vs);
        gl_ctx.attach_shader(prog, fs);
        gl_ctx.link_program(prog);
        assert_eq!(
            gl_ctx.get_program_parameter(prog, gl::LINK_STATUS),
            1,
            "Program link log: {}",
            gl_ctx.get_program_info_log(prog)
        );
        prog
    }

    #[test]
    fn phase5b_webgl2_d3d11_shader_compile_and_triangle_render() {
        let mut gl_ctx = WebGlContext::new(64, 64, true).expect("D3D11 WebGL2 context");
        assert!(gl_ctx.is_webgl2());
        assert!(gl_ctx.renderer_info().contains("Direct3D 11"));

        let vs_src = r#"#version 300 es
            precision highp float;
            layout(location = 0) in vec2 aPos;
            void main() {
                gl_Position = vec4(aPos, 0.0, 1.0);
            }
        "#;
        let fs_src = r#"#version 300 es
            precision highp float;
            uniform vec4 uColor;
            out vec4 fragColor;
            void main() {
                fragColor = uColor;
            }
        "#;

        let prog = build_program(&mut gl_ctx, vs_src, fs_src);
        gl_ctx.use_program(prog);

        let pos_loc = gl_ctx.get_attrib_location(prog, "aPos");
        assert_eq!(pos_loc, 0);
        let color_loc = gl_ctx
            .get_uniform_location(prog, "uColor")
            .expect("uColor location");

        let verts: [f32; 6] = [0.0, 0.6, -0.6, -0.6, 0.6, -0.6];
        let vbo = gl_ctx.create_buffer();
        gl_ctx.bind_buffer(gl::ARRAY_BUFFER, vbo);
        gl_ctx.buffer_data(gl::ARRAY_BUFFER, f32_slice_as_bytes(&verts), gl::STATIC_DRAW);
        gl_ctx.enable_vertex_attrib_array(pos_loc as u32);
        gl_ctx.vertex_attrib_pointer(pos_loc as u32, 2, gl::FLOAT, false, 0, 0);

        // Clear to opaque blue and draw red triangle.
        gl_ctx.clear_color(0.0, 0.0, 1.0, 1.0);
        gl_ctx.clear(gl::COLOR_BUFFER_BIT);
        gl_ctx.uniform4f(color_loc, 1.0, 0.0, 0.0, 1.0);
        gl_ctx.draw_arrays(gl::TRIANGLES, 0, 3);
        assert_eq!(gl_ctx.get_error(), gl::NO_ERROR);

        let mut canvas = CanvasBuffer::new(64, 64);
        gl_ctx.readback_to_canvas_buffer(&mut canvas);

        // Top-left corner (0, 0) must be blue (0xFF0000FF).
        let corner_cb = canvas.pixels[0];
        assert_eq!(corner_cb, 0xFF00_00FF, "corner CanvasBuffer pixel={corner_cb:#010X}");
        // Center (32, 32) must be red (0xFFFF0000).
        let center_cb = canvas.pixels[32 * 64 + 32];
        assert_eq!(center_cb, 0xFFFF_0000, "center CanvasBuffer pixel={center_cb:#010X}");

        let corner_rp = gl_ctx.read_pixels(0, 63, 1, 1);
        assert_eq!(corner_rp, vec![0, 0, 255, 255]);
        let center_rp = gl_ctx.read_pixels(32, 32, 1, 1);
        assert_eq!(center_rp, vec![255, 0, 0, 255]);

        // Update uniform to green, redraw, and verify center pixel becomes green.
        gl_ctx.clear(gl::COLOR_BUFFER_BIT);
        gl_ctx.uniform4f(color_loc, 0.0, 1.0, 0.0, 1.0);
        gl_ctx.draw_arrays(gl::TRIANGLES, 0, 3);

        gl_ctx.readback_to_canvas_buffer(&mut canvas);
        assert_eq!(canvas.pixels[0], 0xFF00_00FF);
        assert_eq!(canvas.pixels[32 * 64 + 32], 0xFF00_FF00);
        let center_green = gl_ctx.read_pixels(32, 32, 1, 1);
        assert_eq!(center_green, vec![0, 255, 0, 255]);
    }

    #[test]
    fn phase5b_webgl1_indexed_draw_and_glsl100_varying() {
        let mut gl_ctx = WebGlContext::new(64, 64, false).expect("D3D11 WebGL1 context");
        assert!(!gl_ctx.is_webgl2());

        let vs_src = r#"
            precision mediump float;
            attribute vec2 aPos;
            attribute vec4 aColor;
            varying vec4 vColor;
            void main() {
                vColor = aColor;
                gl_Position = vec4(aPos, 0.0, 1.0);
            }
        "#;
        let fs_src = r#"
            precision mediump float;
            varying vec4 vColor;
            void main() {
                gl_FragColor = vColor;
            }
        "#;

        let prog = build_program(&mut gl_ctx, vs_src, fs_src);
        gl_ctx.use_program(prog);

        let pos_loc = gl_ctx.get_attrib_location(prog, "aPos") as u32;
        let col_loc = gl_ctx.get_attrib_location(prog, "aColor") as u32;

        // Interleaved quad (x, y, r, g, b, a) with semi-transparent red (alpha = 0.5).
        let vertices: [f32; 24] = [
            -0.5, -0.5, 1.0, 0.0, 0.0, 0.5,
             0.5, -0.5, 1.0, 0.0, 0.0, 0.5,
             0.5,  0.5, 1.0, 0.0, 0.0, 0.5,
            -0.5,  0.5, 1.0, 0.0, 0.0, 0.5,
        ];
        let indices: [u16; 6] = [0, 1, 2, 0, 2, 3];

        let vbo = gl_ctx.create_buffer();
        gl_ctx.bind_buffer(gl::ARRAY_BUFFER, vbo);
        gl_ctx.buffer_data(
            gl::ARRAY_BUFFER,
            f32_slice_as_bytes(&vertices),
            gl::STATIC_DRAW,
        );

        let ibo = gl_ctx.create_buffer();
        gl_ctx.bind_buffer(gl::ELEMENT_ARRAY_BUFFER, ibo);
        gl_ctx.buffer_data(
            gl::ELEMENT_ARRAY_BUFFER,
            u16_slice_as_bytes(&indices),
            gl::STATIC_DRAW,
        );

        let stride = (6 * std::mem::size_of::<f32>()) as i32;
        gl_ctx.enable_vertex_attrib_array(pos_loc);
        gl_ctx.vertex_attrib_pointer(pos_loc, 2, gl::FLOAT, false, stride, 0);
        gl_ctx.enable_vertex_attrib_array(col_loc);
        gl_ctx.vertex_attrib_pointer(
            col_loc,
            4,
            gl::FLOAT,
            false,
            stride,
            2 * std::mem::size_of::<f32>(),
        );

        gl_ctx.clear_color(0.0, 0.0, 1.0, 1.0);
        gl_ctx.clear(gl::COLOR_BUFFER_BIT);
        gl_ctx.enable(gl::BLEND);
        gl_ctx.blend_func(gl::SRC_ALPHA, gl::ONE_MINUS_SRC_ALPHA);
        gl_ctx.draw_elements(gl::TRIANGLES, 6, gl::UNSIGNED_SHORT, 0);
        assert_eq!(gl_ctx.get_error(), gl::NO_ERROR);

        // Corner outside quad remains opaque blue.
        let corner = gl_ctx.read_pixels(2, 2, 1, 1);
        assert_eq!(corner, vec![0, 0, 255, 255]);

        // Center blends 50% red over blue -> (~128, 0, ~128).
        let center = gl_ctx.read_pixels(32, 32, 1, 1);
        assert!(
            (center[0] as i32 - 128).abs() <= 2
                && center[1] <= 2
                && (center[2] as i32 - 128).abs() <= 2,
            "unexpected blended center pixel: {center:?}"
        );
    }

    #[test]
    fn phase5b_webgl2_mvp_matrix_and_texture_and_triangle_fan() {
        let mut gl_ctx = WebGlContext::new(32, 32, true).expect("D3D11 WebGL2 context");

        let vs_src = r#"#version 300 es
            in vec2 aPos;
            in vec2 aUv;
            uniform mat4 uMvp;
            out vec2 vUv;
            void main() {
                vUv = aUv;
                gl_Position = uMvp * vec4(aPos, 0.0, 1.0);
            }
        "#;
        let fs_src = r#"#version 300 es
            precision highp float;
            in vec2 vUv;
            uniform sampler2D uTex;
            out vec4 outColor;
            void main() {
                outColor = texture(uTex, vUv);
            }
        "#;

        let prog = build_program(&mut gl_ctx, vs_src, fs_src);
        gl_ctx.use_program(prog);

        // 1x1 bright cyan texture (0, 255, 255, 255).
        let tex = gl_ctx.create_texture();
        gl_ctx.active_texture(gl::TEXTURE0);
        gl_ctx.bind_texture(gl::TEXTURE_2D, tex);
        gl_ctx.tex_parameteri(gl::TEXTURE_2D, gl::TEXTURE_MIN_FILTER, gl::NEAREST as i32);
        gl_ctx.tex_parameteri(gl::TEXTURE_2D, gl::TEXTURE_MAG_FILTER, gl::NEAREST as i32);
        gl_ctx.tex_parameteri(gl::TEXTURE_2D, gl::TEXTURE_WRAP_S, gl::CLAMP_TO_EDGE as i32);
        gl_ctx.tex_parameteri(gl::TEXTURE_2D, gl::TEXTURE_WRAP_T, gl::CLAMP_TO_EDGE as i32);
        let texel: [u8; 4] = [0, 255, 255, 255];
        gl_ctx.tex_image_2d(
            gl::TEXTURE_2D,
            0,
            gl::RGBA,
            1,
            1,
            0,
            gl::RGBA,
            gl::UNSIGNED_BYTE,
            Some(&texel),
        );

        let tex_loc = gl_ctx.get_uniform_location(prog, "uTex").expect("uTex");
        gl_ctx.uniform1i(tex_loc, 0);

        // Translation matrix shifting quad right by +0.5 in X (column-major).
        let mvp: [f32; 16] = [
            1.0, 0.0, 0.0, 0.0,
            0.0, 1.0, 0.0, 0.0,
            0.0, 0.0, 1.0, 0.0,
            0.5, 0.0, 0.0, 1.0,
        ];
        let mvp_loc = gl_ctx.get_uniform_location(prog, "uMvp").expect("uMvp");
        gl_ctx.uniform_matrix4fv(mvp_loc, false, &mvp);

        // Quad centered at origin [-0.4..0.4], shifted to [0.1..0.9] by uMvp, drawn as TRIANGLE_FAN.
        let quad: [f32; 16] = [
            -0.4, -0.4, 0.0, 0.0,
             0.4, -0.4, 1.0, 0.0,
             0.4,  0.4, 1.0, 1.0,
            -0.4,  0.4, 0.0, 1.0,
        ];
        let vbo = gl_ctx.create_buffer();
        gl_ctx.bind_buffer(gl::ARRAY_BUFFER, vbo);
        gl_ctx.buffer_data(gl::ARRAY_BUFFER, f32_slice_as_bytes(&quad), gl::STATIC_DRAW);

        let pos_loc = gl_ctx.get_attrib_location(prog, "aPos") as u32;
        let uv_loc = gl_ctx.get_attrib_location(prog, "aUv") as u32;
        let stride = (4 * std::mem::size_of::<f32>()) as i32;
        gl_ctx.enable_vertex_attrib_array(pos_loc);
        gl_ctx.vertex_attrib_pointer(pos_loc, 2, gl::FLOAT, false, stride, 0);
        gl_ctx.enable_vertex_attrib_array(uv_loc);
        gl_ctx.vertex_attrib_pointer(uv_loc, 2, gl::FLOAT, false, stride, 8);

        gl_ctx.clear_color(0.0, 0.0, 0.0, 1.0);
        gl_ctx.clear(gl::COLOR_BUFFER_BIT);
        gl_ctx.draw_arrays(gl::TRIANGLE_FAN, 0, 4);
        assert_eq!(gl_ctx.get_error(), gl::NO_ERROR);

        // Left side (x = 4, NDC ~ -0.75) stays black; right side (x = 24, NDC ~ +0.5) is cyan!
        assert_eq!(gl_ctx.read_pixels(4, 16, 1, 1), vec![0, 0, 0, 255]);
        assert_eq!(gl_ctx.read_pixels(24, 16, 1, 1), vec![0, 255, 255, 255]);

        // Verify dynamic resize recreates offscreen targets cleanly.
        gl_ctx.resize(48, 48).expect("resize");
        assert_eq!((gl_ctx.width(), gl_ctx.height()), (48, 48));
    }

    #[test]
    fn phase5b_webgl2_depth_test_chained_mat_mul_and_varying_remap() {
        let mut gl_ctx = WebGlContext::new(32, 32, true).expect("D3D11 WebGL2 context");

        // VS outputs vUnused + vColor; FS only reads vColor (triggers link-time semantic remap),
        // uses chained mat4 * mat4 * vec4, helper function, and negative OpenGL NDC Z.
        let vs_src = r#"#version 300 es
            in vec3 aPos;
            uniform mat4 uProj;
            uniform mat4 uModel;
            uniform vec3 uBaseColor;
            out vec2 vUnused;
            out vec3 vColor;
            vec4 transformPos(vec3 p) {
                return uProj * uModel * vec4(p, 1.0);
            }
            void main() {
                vUnused = aPos.xy;
                vColor = uBaseColor;
                gl_Position = transformPos(aPos);
            }
        "#;
        let fs_src = r#"#version 300 es
            precision highp float;
            in vec3 vColor;
            out vec4 fragColor;
            void main() {
                fragColor = vec4(mix(vec3(0.0), vColor, 1.0), 1.0);
            }
        "#;

        let prog = build_program(&mut gl_ctx, vs_src, fs_src);
        gl_ctx.use_program(prog);

        let identity: [f32; 16] = [
            1.0, 0.0, 0.0, 0.0,
            0.0, 1.0, 0.0, 0.0,
            0.0, 0.0, 1.0, 0.0,
            0.0, 0.0, 0.0, 1.0,
        ];
        let proj_loc = gl_ctx.get_uniform_location(prog, "uProj").expect("uProj");
        let model_loc = gl_ctx.get_uniform_location(prog, "uModel").expect("uModel");
        let col_loc = gl_ctx
            .get_uniform_location(prog, "uBaseColor")
            .expect("uBaseColor");
        gl_ctx.uniform_matrix4fv(proj_loc, false, &identity);
        gl_ctx.uniform_matrix4fv(model_loc, false, &identity);

        let pos_loc = gl_ctx.get_attrib_location(prog, "aPos") as u32;
        let vbo = gl_ctx.create_buffer();
        gl_ctx.bind_buffer(gl::ARRAY_BUFFER, vbo);
        gl_ctx.enable_vertex_attrib_array(pos_loc);
        gl_ctx.vertex_attrib_pointer(pos_loc, 3, gl::FLOAT, false, 0, 0);

        gl_ctx.enable(gl::DEPTH_TEST);
        gl_ctx.depth_func(gl::LESS);
        gl_ctx.clear_color(0.0, 0.0, 0.0, 1.0);
        gl_ctx.clear_depth(1.0);
        gl_ctx.clear(gl::COLOR_BUFFER_BIT | gl::DEPTH_BUFFER_BIT);

        // Near quad at OpenGL NDC z = -0.5 (red).
        let near_quad: [f32; 18] = [
            -0.8, -0.8, -0.5,  0.8, -0.8, -0.5,  0.8,  0.8, -0.5,
            -0.8, -0.8, -0.5,  0.8,  0.8, -0.5, -0.8,  0.8, -0.5,
        ];
        gl_ctx.buffer_data(
            gl::ARRAY_BUFFER,
            f32_slice_as_bytes(&near_quad),
            gl::DYNAMIC_DRAW,
        );
        gl_ctx.uniform3f(col_loc, 1.0, 0.0, 0.0);
        gl_ctx.draw_arrays(gl::TRIANGLES, 0, 6);

        // Far quad at OpenGL NDC z = +0.5 (green) drawn AFTER near quad: must be occluded by depth test.
        let far_quad: [f32; 18] = [
            -0.8, -0.8, 0.5,  0.8, -0.8, 0.5,  0.8,  0.8, 0.5,
            -0.8, -0.8, 0.5,  0.8,  0.8, 0.5, -0.8,  0.8, 0.5,
        ];
        gl_ctx.buffer_data(
            gl::ARRAY_BUFFER,
            f32_slice_as_bytes(&far_quad),
            gl::DYNAMIC_DRAW,
        );
        gl_ctx.uniform3f(col_loc, 0.0, 1.0, 0.0);
        gl_ctx.draw_arrays(gl::TRIANGLES, 0, 6);
        assert_eq!(gl_ctx.get_error(), gl::NO_ERROR);

        // Center must remain red (near quad at z = -0.5 was NOT clipped and occluded far quad at z = +0.5).
        assert_eq!(gl_ctx.read_pixels(16, 16, 1, 1), vec![255, 0, 0, 255]);
    }
}
