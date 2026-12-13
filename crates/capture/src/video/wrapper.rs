use std::{
    ffi::{CString, c_int, c_uint, c_void},
    ops::Deref,
    ptr,
};

use ffmpeg_next::{
    Rational,
    ffi::{
        AV_HWFRAME_MAP_READ, AV_OPT_SEARCH_CHILDREN, AVBufferRef, AVBufferSrcParameters,
        AVDRMFrameDescriptor, AVFILTER_FLAG_HWDEVICE, AVFilter, AVFilterContext, AVFilterGraph,
        AVFilterInOut, AVFrame, AVHWDeviceType, AVHWFramesContext, AVOptionType, AVPixelFormat,
        AVVulkanDeviceContext, av_buffer_create, av_buffer_default_free, av_buffer_ref,
        av_buffer_unref, av_buffersrc_parameters_alloc, av_buffersrc_parameters_set,
        av_frame_alloc, av_frame_free, av_free, av_hwdevice_ctx_create, av_hwframe_ctx_alloc,
        av_hwframe_ctx_init, av_hwframe_map, av_mallocz, av_opt_set_array, av_strdup,
        avfilter_get_by_name, avfilter_graph_alloc, avfilter_graph_alloc_filter,
        avfilter_graph_config, avfilter_graph_free, avfilter_graph_segment_apply,
        avfilter_graph_segment_create_filters, avfilter_graph_segment_free,
        avfilter_graph_segment_parse, avfilter_init_str, avfilter_inout_alloc, avfilter_inout_free,
        avfilter_link,
    },
};
use gpui_kit::drm::{DrmFourcc, DrmModifier};

macro_rules! impl_gpu_device_ctx {
    ($struct:ident, $device_type:expr) => {
        impl $struct {
            pub(crate) fn new() -> Option<Self> {
                Some(Self(GpuDeviceCtx::new($device_type)?))
            }

            pub(crate) unsafe fn into_raw(self) -> *mut AVBufferRef {
                unsafe { self.0.into_raw() }
            }
        }

        impl Deref for $struct {
            type Target = GpuDeviceCtx;

            fn deref(&self) -> &Self::Target {
                &self.0
            }
        }
    };
}

#[derive(Clone)]
pub(crate) struct VulkanDeviceCtx(GpuDeviceCtx);

#[derive(Clone)]
pub(crate) struct VaapiDeviceCtx(GpuDeviceCtx);

impl_gpu_device_ctx!(VulkanDeviceCtx, AVHWDeviceType::AV_HWDEVICE_TYPE_VULKAN);
impl_gpu_device_ctx!(VaapiDeviceCtx, AVHWDeviceType::AV_HWDEVICE_TYPE_VAAPI);

pub(crate) struct GpuDeviceCtx(*mut AVBufferRef);

impl GpuDeviceCtx {
    fn new(type_: AVHWDeviceType) -> Option<Self> {
        let mut device_context: *mut AVBufferRef = std::ptr::null_mut();

        unsafe {
            let err = av_hwdevice_ctx_create(
                &raw mut device_context,
                type_,
                std::ptr::null(),
                std::ptr::null_mut(),
                0,
            );

            let device = GpuDeviceCtx(device_context);
            if err < 0 {
                // `device` will be unreffed by impl Drop
                return None;
            }

            Some(device)
        }
    }

    fn as_ptr(&self) -> *mut AVBufferRef {
        self.0
    }

    pub(crate) unsafe fn into_raw(self) -> *mut AVBufferRef {
        let ptr = self.0;
        std::mem::forget(self);

        ptr
    }
}

impl Clone for GpuDeviceCtx {
    fn clone(&self) -> Self {
        unsafe { GpuDeviceCtx(av_buffer_ref(self.0 as *const _)) }
    }
}

impl Drop for GpuDeviceCtx {
    fn drop(&mut self) {
        unsafe {
            if !self.0.is_null() {
                av_buffer_unref(&raw mut self.0);
            }
        }
    }
}

pub(crate) struct HWFrameContextBuilder(*mut AVBufferRef);

impl Drop for HWFrameContextBuilder {
    fn drop(&mut self) {
        unsafe {
            if !self.0.is_null() {
                av_buffer_unref(&raw mut self.0);
            }
        }
    }
}

impl HWFrameContextBuilder {
    pub(crate) fn new(device: &GpuDeviceCtx) -> Option<Self> {
        unsafe {
            let frame_ctx = av_hwframe_ctx_alloc(device.as_ptr());

            if frame_ctx.is_null() {
                return None;
            }

            Some(Self(frame_ctx))
        }
    }

    pub(crate) fn build(self) -> Option<HWFrameContext> {
        unsafe {
            let ptr = self.0;
            // Prevent the builder's Drop from unreffing. Ownership transfers
            // to HWFrameContext (or we unref on error below).
            std::mem::forget(self);

            let err = av_hwframe_ctx_init(ptr);
            let ctx = HWFrameContext(ptr);

            if err < 0 {
                // `ctx` will be unreffed by its Drop
                return None;
            }

            Some(ctx)
        }
    }

    pub(crate) fn as_ctx_ptr(&self) -> *mut AVHWFramesContext {
        unsafe { (*self.0).data as *mut AVHWFramesContext }
    }

    pub(crate) fn set_format(self, format: AVPixelFormat) -> Self {
        unsafe {
            (*self.as_ctx_ptr()).format = format;
        }

        self
    }

    pub(crate) fn set_sw_format(self, format: AVPixelFormat) -> Self {
        unsafe {
            (*self.as_ctx_ptr()).sw_format = format;
        }

        self
    }

    pub(crate) fn set_width(self, width: i32) -> Self {
        unsafe {
            (*self.as_ctx_ptr()).width = width;
        }

        self
    }

    pub(crate) fn set_height(self, height: i32) -> Self {
        unsafe {
            (*self.as_ctx_ptr()).height = height;
        }

        self
    }

    pub(crate) fn set_initial_pool_size(self, value: i32) -> Self {
        unsafe {
            (*self.as_ctx_ptr()).initial_pool_size = value;
        }

        self
    }
}

pub(crate) struct HWFrameContext(*mut AVBufferRef);

impl HWFrameContext {
    unsafe fn into_raw(self) -> *mut AVBufferRef {
        let ptr = self.0;
        std::mem::forget(self);

        ptr
    }
}

impl Clone for HWFrameContext {
    fn clone(&self) -> Self {
        unsafe { HWFrameContext(av_buffer_ref(self.0 as *const _)) }
    }
}

impl Drop for HWFrameContext {
    fn drop(&mut self) {
        unsafe {
            if !self.0.is_null() {
                av_buffer_unref(&raw mut self.0);
            }
        }
    }
}

pub struct Filter {
    ptr: *const AVFilter,
    pub(crate) ctx: *mut AVFilterContext,

    is_committed: bool,
}

// impl<'a> Drop for Filter<'a> {
//     fn drop(&mut self) {
//         unsafe {
//             avfilter_free(self.ctx);
//         }
//     }
// }

impl Filter {
    pub(crate) fn find(name: &str) -> Option<Self> {
        let name = CString::new(name).unwrap();

        unsafe {
            let ptr = avfilter_get_by_name(name.as_ptr());

            if ptr.is_null() {
                None
            } else {
                Some(Self {
                    ptr,
                    ctx: std::ptr::null_mut(),
                    is_committed: false,
                })
            }
        }
    }

    fn commit_to_graph(&mut self) -> Option<()> {
        if self.is_committed {
            return None;
        }

        let err = unsafe { avfilter_init_str(self.ctx, ptr::null()) };

        if err < 0 {
            None
        } else {
            self.is_committed = true;

            Some(())
        }
    }
}

pub(crate) struct BufferFilterBuilder {
    filter: Filter,
    params: *mut AVBufferSrcParameters,
}

impl BufferFilterBuilder {
    pub(crate) fn new(filter: Filter) -> Option<Self> {
        unsafe {
            let params = av_buffersrc_parameters_alloc();

            if params.is_null() {
                None
            } else {
                Some(Self { filter, params })
            }
        }
    }

    pub(crate) fn build(self) -> Option<Filter> {
        let ctx = self.filter.ctx;

        let err = unsafe { av_buffersrc_parameters_set(ctx, self.params) };
        let value = if err < 0 { None } else { Some(self.filter) };

        unsafe {
            av_free(self.params as *mut _);
        }

        value
    }

    pub(crate) fn set_width(self, width: i32) -> Self {
        unsafe {
            (*self.params).width = width;
        }

        self
    }

    pub(crate) fn set_height(self, height: i32) -> Self {
        unsafe {
            (*self.params).height = height;
        }

        self
    }

    pub(crate) fn set_time_base(self, value: Rational) -> Self {
        unsafe {
            (*self.params).time_base = value.into();
        }

        self
    }

    pub(crate) fn set_aspect_ratio(self, value: Rational) -> Self {
        unsafe {
            (*self.params).sample_aspect_ratio = value.into();
        }

        self
    }

    pub(crate) fn set_format(self, format: AVPixelFormat) -> Self {
        unsafe {
            (*self.params).format = format as i32;
        }

        self
    }

    pub(crate) fn set_hw_frame_ctx(self, ctx: HWFrameContext) -> Self {
        unsafe {
            (*self.params).hw_frames_ctx = ctx.into_raw();
        }

        self
    }
}

pub(crate) struct BufferSinkFilterBuilder {
    filter: Filter,
}

impl BufferSinkFilterBuilder {
    pub(crate) fn build(self) -> Filter {
        self.filter
    }

    pub(crate) fn set_pixel_formats(self, formats: &[AVPixelFormat]) -> Option<Self> {
        let opt_name = CString::new("pixel_formats").unwrap();

        unsafe {
            let err = av_opt_set_array(
                self.filter.ctx as *mut _,
                opt_name.as_ptr(),
                AV_OPT_SEARCH_CHILDREN,
                0,
                formats.len() as c_uint,
                AVOptionType::AV_OPT_TYPE_PIXEL_FMT,
                formats.as_ptr() as *const c_void,
            );

            if err < 0 { None } else { Some(self) }
        }
    }
}

pub struct Graph(*mut AVFilterGraph);

impl Drop for Graph {
    fn drop(&mut self) {
        unsafe {
            avfilter_graph_free(&raw mut self.0);
        }
    }
}

impl Graph {
    pub(crate) fn new() -> Option<Self> {
        unsafe {
            let ptr = avfilter_graph_alloc();

            if ptr.is_null() { None } else { Some(Self(ptr)) }
        }
    }

    pub(crate) fn config(&self) -> Option<()> {
        unsafe {
            let err = avfilter_graph_config(self.0, ptr::null_mut());

            if err < 0 { None } else { Some(()) }
        }
    }

    pub(crate) fn alloc_filter_by_name(
        &self,
        filter_name: &str,
        node_name: &str,
    ) -> Option<Filter> {
        let mut filter = Filter::find(filter_name)?;

        let node_name = CString::new(node_name).unwrap();
        unsafe {
            filter.ctx = avfilter_graph_alloc_filter(self.0, filter.ptr, node_name.as_ptr());

            if filter.ctx.is_null() {
                None
            } else {
                Some(filter)
            }
        }
    }

    pub(crate) fn create_buffer_filter(
        &self,
        node_name: &str,
        f: impl FnOnce(BufferFilterBuilder) -> BufferFilterBuilder,
    ) -> Option<Filter> {
        let filter = self.alloc_filter_by_name("buffer", node_name)?;

        let buffer_filter = BufferFilterBuilder::new(filter)?;
        let mut filter = f(buffer_filter).build()?;
        filter.commit_to_graph();

        Some(filter)
    }

    pub(crate) fn create_buffersink_filter(
        &self,
        node_name: &str,
        f: impl FnOnce(BufferSinkFilterBuilder) -> BufferSinkFilterBuilder,
    ) -> Option<Filter> {
        let filter = self.alloc_filter_by_name("buffersink", node_name)?;

        let filter = BufferSinkFilterBuilder { filter };
        let mut filter = f(filter).build();
        filter.commit_to_graph();

        Some(filter)
    }
}

pub(crate) struct Parser<'a> {
    graph: &'a Graph,

    inputs: *mut AVFilterInOut,
    outputs: *mut AVFilterInOut,

    gpu_device: Option<GpuDeviceCtx>,
}

impl<'a> Parser<'a> {
    pub(crate) fn new(graph: &Graph) -> Parser<'_> {
        Parser {
            graph,
            inputs: ptr::null_mut(),
            outputs: ptr::null_mut(),
            gpu_device: None,
        }
    }

    pub(crate) fn input(mut self, name: &str, filter: &Filter, pad: usize) -> Self {
        unsafe {
            let input = avfilter_inout_alloc();
            if input.is_null() {
                panic!("out of memory");
            }

            let name = CString::new(name).unwrap();

            (*input).name = av_strdup(name.as_ptr());
            (*input).filter_ctx = filter.ctx;
            (*input).pad_idx = pad as c_int;
            (*input).next = ptr::null_mut();

            if self.inputs.is_null() {
                self.inputs = input;
            } else {
                (*self.inputs).next = input;
            }
        }

        self
    }

    pub(crate) fn output(mut self, name: &str, filter: &Filter, pad: usize) -> Self {
        unsafe {
            let output = avfilter_inout_alloc();

            if output.is_null() {
                panic!("out of memory");
            }

            let name = CString::new(name).unwrap();

            (*output).name = av_strdup(name.as_ptr());
            (*output).filter_ctx = filter.ctx;
            (*output).pad_idx = pad as c_int;
            (*output).next = ptr::null_mut();

            if self.outputs.is_null() {
                self.outputs = output;
            } else {
                (*self.outputs).next = output;
            }
        }

        self
    }

    pub(crate) fn with_gpu_device(mut self, gpu_device: &GpuDeviceCtx) -> Self {
        self.gpu_device = Some(gpu_device.clone());
        self
    }

    pub(crate) fn parse(mut self, spec: &str) {
        unsafe {
            let spec = CString::new(spec).unwrap();

            let mut seg = ptr::null_mut();
            let result = avfilter_graph_segment_parse(self.graph.0, spec.as_ptr(), 0, &mut seg);
            assert!(
                result >= 0,
                "Failed to parse segments: {}",
                ffmpeg_next::Error::from(result)
            );

            let result = avfilter_graph_segment_create_filters(seg, 0);
            assert!(
                result >= 0,
                "Failed to create segment filters: {}",
                ffmpeg_next::Error::from(result)
            );

            if let Some(device) = self.gpu_device.as_ref() {
                let chains = std::slice::from_raw_parts_mut((*seg).chains, (*seg).nb_chains);

                for chain in chains {
                    let filter_params =
                        std::slice::from_raw_parts_mut((**chain).filters, (**chain).nb_filters);

                    for params in filter_params {
                        let ctx = (**params).filter;
                        if ctx.is_null() {
                            continue;
                        }

                        let uses_hw_device = ((*(*ctx).filter).flags & AVFILTER_FLAG_HWDEVICE) != 0;
                        if !uses_hw_device {
                            continue;
                        }

                        (*ctx).hw_device_ctx = device.clone().into_raw();

                        let device_ref = (*ctx).hw_device_ctx;
                        assert!(!device_ref.is_null());

                        let device_ctx = (*device_ref)
                            .data
                            .cast::<ffmpeg_next::ffi::AVHWDeviceContext>();
                        assert!(!device_ctx.is_null());

                        // Parser is also used by VAAPI, so check the device type first.
                        if (*device_ctx).type_ == AVHWDeviceType::AV_HWDEVICE_TYPE_VULKAN {
                            let vulkan_ctx = (*device_ctx).hwctx.cast::<AVVulkanDeviceContext>();
                            assert!(!vulkan_ctx.is_null());

                            eprintln!("Vulkan queue_flags: {:#x}", (*vulkan_ctx).queue_flags);
                        }
                    }
                }
            }

            let mut conversion_input = ptr::null_mut();
            let mut conversion_output = ptr::null_mut();

            let result =
                avfilter_graph_segment_apply(seg, 0, &mut conversion_input, &mut conversion_output);

            assert!(
                result >= 0,
                "Failed to apply filter segment: {}",
                ffmpeg_next::Error::from(result)
            );

            let source_output = self.outputs;
            let sink_input = self.inputs;

            let result = avfilter_link(
                (*source_output).filter_ctx,
                (*source_output).pad_idx as c_uint,
                (*conversion_input).filter_ctx,
                (*conversion_input).pad_idx as c_uint,
            );
            assert!(
                result >= 0,
                "Failed to link Source to conversion filter: {}",
                ffmpeg_next::Error::from(result),
            );

            let result = avfilter_link(
                (*conversion_output).filter_ctx,
                (*conversion_output).pad_idx as c_uint,
                (*sink_input).filter_ctx,
                (*sink_input).pad_idx as c_uint,
            );
            assert!(
                result >= 0,
                "Failed to link conversion filter to Sink: {}",
                ffmpeg_next::Error::from(result),
            );

            avfilter_inout_free(&mut conversion_input);
            avfilter_inout_free(&mut conversion_output);

            avfilter_inout_free(&mut self.inputs);
            avfilter_inout_free(&mut self.outputs);

            avfilter_graph_segment_free(&mut seg);
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DrmInfo {
    pub fd: i64,

    pub width: i32,
    pub height: i32,

    pub format: DrmFourcc,
    pub modifier: DrmModifier,

    // One plain since we're explicitly requesting RGBA
    pub plane_offset: u32,
    pub plane_stride: i32,
}

impl From<gpui_kit::DMABuffer> for DrmInfo {
    fn from(value: gpui_kit::DMABuffer) -> Self {
        // Should be one plane since we expect RGBA
        assert!(value.planes.len() == 1);

        Self {
            fd: value.fd as i64,
            width: value.width as i32,
            height: value.height as i32,
            format: value.format.code,
            modifier: value.format.modifier,
            plane_offset: value.planes[0].offset as u32,
            plane_stride: value.planes[0].stride as i32,
        }
    }
}

pub struct DrmFrame {
    av_frame: *mut AVFrame,
}

impl Drop for DrmFrame {
    fn drop(&mut self) {
        unsafe {
            av_frame_free(&raw mut self.av_frame);
        }
    }
}

impl DrmFrame {
    pub fn new(drm_info: &DrmInfo) -> Self {
        unsafe {
            let desc = av_mallocz(std::mem::size_of::<AVDRMFrameDescriptor>())
                as *mut AVDRMFrameDescriptor;
            if desc.is_null() {
                panic!("Failed to allocate AVDRMFrameDescriptor");
            }

            (*desc).nb_objects = 1;
            (*desc).objects[0].fd = drm_info.fd as i32;
            (*desc).objects[0].size = (drm_info.plane_stride * drm_info.height) as usize;
            (*desc).objects[0].format_modifier = drm_info.modifier.into();

            (*desc).nb_layers = 1;
            (*desc).layers[0].format = drm_info.format as u32;
            (*desc).layers[0].nb_planes = 1;

            (*desc).layers[0].planes[0].object_index = 0;
            (*desc).layers[0].planes[0].offset = drm_info.plane_offset as isize;
            (*desc).layers[0].planes[0].pitch = drm_info.plane_stride as isize;

            let drm_frame = av_frame_alloc();
            if drm_frame.is_null() {
                panic!("Unable to allocate DRMFrame");
            }

            (*drm_frame).format = AVPixelFormat::AV_PIX_FMT_DRM_PRIME as i32;
            (*drm_frame).width = drm_info.width;
            (*drm_frame).height = drm_info.height;
            (*drm_frame).data[0] = desc as *mut u8;
            (*drm_frame).linesize[0] = std::mem::size_of::<AVDRMFrameDescriptor>() as i32;

            (*drm_frame).buf[0] = av_buffer_create(
                desc as *mut u8,
                std::mem::size_of::<AVDRMFrameDescriptor>(),
                Some(av_buffer_default_free),
                std::ptr::null_mut(),
                0,
            );

            if (*drm_frame).buf[0].is_null() {
                panic!("Failed to create frame buffer");
            }

            Self {
                av_frame: drm_frame,
            }
        }
    }
}

macro_rules! impl_gpu_frame {
    ($struct:ident, $format:expr) => {
        impl $struct {
            pub fn new(drm_frame: DrmFrame, hw_frames_ctx: HWFrameContext) -> Self {
                Self(GpuFrame::new($format, drm_frame, hw_frames_ctx))
            }
        }

        impl Deref for $struct {
            type Target = GpuFrame;

            fn deref(&self) -> &Self::Target {
                &self.0
            }
        }
    };
}

pub struct VaapiFrame(GpuFrame);
pub struct VulkanFrame(GpuFrame);

impl_gpu_frame!(VulkanFrame, AVPixelFormat::AV_PIX_FMT_VULKAN);
impl_gpu_frame!(VaapiFrame, AVPixelFormat::AV_PIX_FMT_VAAPI);

pub struct GpuFrame {
    pub(crate) av_frame: *mut AVFrame,
    #[expect(dead_code)]
    drm_frame: DrmFrame,
}

impl Drop for GpuFrame {
    fn drop(&mut self) {
        unsafe {
            av_frame_free(&raw mut self.av_frame);
        }
    }
}

impl GpuFrame {
    fn new(format: AVPixelFormat, drm_frame: DrmFrame, hw_frames_ctx: HWFrameContext) -> Self {
        unsafe {
            let vaapi_frame = av_frame_alloc();
            if vaapi_frame.is_null() {
                panic!("Unable to allocate GPU Frame");
            }

            (*vaapi_frame).format = format as i32;
            (*vaapi_frame).hw_frames_ctx = hw_frames_ctx.clone().into_raw();

            let err = av_hwframe_map(vaapi_frame, drm_frame.av_frame, AV_HWFRAME_MAP_READ as i32);
            if err < 0 {
                panic!("Failed to map the DRMFrame to the VAAPIFrame");
            }

            Self {
                drm_frame,
                av_frame: vaapi_frame,
            }
        }
    }
}
