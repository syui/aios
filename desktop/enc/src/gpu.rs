// GPU の仕事 (Vulkan): aiwm の絵と窓のバッファを重ねて NV12 にし (計算のキュー)、H.264 にする (動画のキュー)
// どちらも、終わるまで待ってから返る。1 枚に 1〜2 ms なので、60 fps なら間に合う
use ash::ext::{external_memory_dma_buf, image_drm_format_modifier, queue_family_foreign};
use ash::khr::{external_memory_fd, video_encode_h264, video_encode_queue, video_queue};
use ash::vk::native::*;
use ash::{Device, Entry, Instance, vk};
use std::collections::HashMap;
use std::mem::zeroed;
use std::os::fd::{AsRawFd, IntoRawFd, OwnedFd};

pub type Res<T> = Result<T, String>;

const NV12: vk::Format = vk::Format::G8_B8R8_2PLANE_420_UNORM;
const ALL: vk::PipelineStageFlags2 = vk::PipelineStageFlags2::ALL_COMMANDS;
/// 重ねた絵を置いておく枚数
pub const PICS: usize = 4;
/// 1 枚の H.264 が入る大きさ
const BITS: u64 = 8 << 20;

#[derive(Clone, Copy)]
pub struct Want {
    pub size: (u32, u32),
    pub fps: u32,
    /// I フレームの間
    pub gop: u32,
    /// bit/秒: ふつうと、いちばん多いとき
    pub rate: (u64, u64),
    pub quality: u32,
}

/// 重ねかた。below は下に敷くバッファの番号 (なければ 0)
#[derive(Clone, Copy, Default)]
pub struct Layers {
    pub below: u32,
    pub src: (i32, i32),
    pub dst: (i32, i32, i32, i32),
    pub cursor: (i32, i32),
    pub cursor_size: (i32, i32),
}

/// よその作ったバッファ (dma-buf)
pub struct Foreign {
    pub size: (u32, u32),
    pub fourcc: u32,
    pub modifier: u64,
    pub offset: u32,
    pub stride: u32,
}

struct Buf {
    buf: vk::Buffer,
    map: *mut u8,
}

#[derive(Clone, Copy)]
struct Img {
    image: vk::Image,
    mem: vk::DeviceMemory,
    view: vk::ImageView,
}

pub struct Gpu {
    _entry: Entry,
    _inst: Instance,
    dev: Device,
    vq: video_queue::Device,
    ve: video_encode_queue::Device,
    memfd: external_memory_fd::Device,
    types: vk::PhysicalDeviceMemoryProperties,
    families: [u32; 2],
    queues: [vk::Queue; 2],
    cmds: [vk::CommandBuffer; 2],
    fences: [vk::Fence; 2],
    pub name: String,
    want: Want,
    coded: (u32, u32),
    desk: Buf,
    desk_len: usize,
    nv12: Buf,
    bits: Buf,
    pics: [(Img, bool); PICS],
    none: Img,
    dpb: [Img; 2],
    below: HashMap<u32, Img>,
    pipe: vk::Pipeline,
    layout: vk::PipelineLayout,
    set: vk::DescriptorSet,
    query: vk::QueryPool,
    session: vk::VideoSessionKHR,
    params: vk::VideoSessionParametersKHR,
    mode: vk::VideoEncodeRateControlModeFlagsKHR,
    /// いくつめの絵か (I フレームから)、I フレームの数、つぎに書く参照の枚
    n: u32,
    idr: u16,
    slot: usize,
    begun: bool,
    pub sps: Vec<u8>,
    pub pps: Vec<u8>,
}

fn vke<T>(r: ash::prelude::VkResult<T>, what: &str) -> Res<T> {
    r.map_err(|e| format!("{what}: {e:?}"))
}

fn ok(r: vk::Result, what: &str) -> Res<()> {
    if r == vk::Result::SUCCESS { Ok(()) } else { Err(format!("{what}: {r:?}")) }
}

/// DRM の形の名前から
fn format(fourcc: u32) -> Option<vk::Format> {
    Some(match &fourcc.to_le_bytes() {
        b"XR24" | b"AR24" => vk::Format::B8G8R8A8_UNORM,
        b"XB24" | b"AB24" => vk::Format::R8G8B8A8_UNORM,
        b"XB30" | b"AB30" => vk::Format::A2B10G10R10_UNORM_PACK32,
        b"XR30" | b"AR30" => vk::Format::A2R10G10B10_UNORM_PACK32,
        b"XB4H" | b"AB4H" => vk::Format::R16G16B16A16_SFLOAT,
        _ => return None,
    })
}

/// 動画の形 (H.264 High、4:2:0、8 ビット)。プログラムが終わるまで使うので、持ちっぱなし
fn profile() -> &'static vk::VideoProfileInfoKHR<'static> {
    let h = Box::leak(Box::new(vk::VideoEncodeH264ProfileInfoKHR::default().std_profile_idc(StdVideoH264ProfileIdc_STD_VIDEO_H264_PROFILE_IDC_HIGH)));
    let u = Box::leak(Box::new(
        vk::VideoEncodeUsageInfoKHR::default()
            .video_usage_hints(vk::VideoEncodeUsageFlagsKHR::RECORDING)
            .video_content_hints(vk::VideoEncodeContentFlagsKHR::DESKTOP)
            .tuning_mode(vk::VideoEncodeTuningModeKHR::HIGH_QUALITY),
    ));
    Box::leak(Box::new(
        vk::VideoProfileInfoKHR::default()
            .video_codec_operation(vk::VideoCodecOperationFlagsKHR::ENCODE_H264)
            .chroma_subsampling(vk::VideoChromaSubsamplingFlagsKHR::TYPE_420)
            .luma_bit_depth(vk::VideoComponentBitDepthFlagsKHR::TYPE_8)
            .chroma_bit_depth(vk::VideoComponentBitDepthFlagsKHR::TYPE_8)
            .push_next(h)
            .push_next(u),
    ))
}

/// H.264 の並び (00 00 01 で区切ったもの) を NAL に分ける
pub fn nals(b: &[u8]) -> Vec<&[u8]> {
    let mut starts = vec![];
    let mut i = 0;
    while i + 3 <= b.len() {
        if b[i..i + 3] == [0, 0, 1] {
            starts.push(i);
            i += 3;
        } else {
            i += 1;
        }
    }
    let end = |k: usize| starts.get(k + 1).map_or(b.len(), |e| *e);
    (0..starts.len())
        .map(|k| {
            let mut n = &b[starts[k] + 3..end(k)];
            while let [rest @ .., 0] = n {
                n = rest;
            }
            n
        })
        .filter(|n| !n.is_empty())
        .collect()
}

impl Gpu {
    pub fn new(want: Want) -> Res<Gpu> {
        let entry = unsafe { Entry::load() }.map_err(|e| format!("no Vulkan: {e}"))?;
        let app = vk::ApplicationInfo::default().application_name(c"aivideo").api_version(vk::API_VERSION_1_3);
        let inst = vke(unsafe { entry.create_instance(&vk::InstanceCreateInfo::default().application_info(&app), None) }, "vkCreateInstance")?;
        let need = [
            video_queue::NAME,
            video_encode_queue::NAME,
            video_encode_h264::NAME,
            external_memory_fd::NAME,
            external_memory_dma_buf::NAME,
            image_drm_format_modifier::NAME,
            queue_family_foreign::NAME,
        ];
        let mut found = None;
        for phys in vke(unsafe { inst.enumerate_physical_devices() }, "vkEnumeratePhysicalDevices")? {
            let have = unsafe { inst.enumerate_device_extension_properties(phys) }.unwrap_or_default();
            if !need.iter().all(|n| have.iter().any(|h| h.extension_name_as_c_str() == Ok(n))) {
                continue;
            }
            let fams = unsafe { inst.get_physical_device_queue_family_properties(phys) };
            let video = fams.iter().position(|f| f.queue_flags.contains(vk::QueueFlags::VIDEO_ENCODE_KHR));
            // 絵を描くのとは別の、計算だけのキュー (ゲームを待たせない)。なければ、計算できるもの
            let only = |f: &&vk::QueueFamilyProperties| f.queue_flags.contains(vk::QueueFlags::COMPUTE);
            let comp = fams.iter().position(|f| only(&f) && !f.queue_flags.contains(vk::QueueFlags::GRAPHICS)).or(fams.iter().position(|f| only(&f)));
            if let (Some(c), Some(v)) = (comp, video) {
                found = Some((phys, [c as u32, v as u32]));
                break;
            }
        }
        let (phys, families) = found.ok_or("no GPU here can encode H.264 with Vulkan")?;
        let props = unsafe { inst.get_physical_device_properties(phys) };
        let types = unsafe { inst.get_physical_device_memory_properties(phys) };
        let pri = [1.0];
        let ext = need.map(|n| n.as_ptr());
        // ゲームが GPU を使いきっていても、重ねるのを先にしてもらう。だめと言われたら、ふつうに
        let make = |level: Option<vk::QueueGlobalPriorityKHR>| {
            let mut g = vk::DeviceQueueGlobalPriorityCreateInfoKHR::default().global_priority(level.unwrap_or_default());
            let mut qs = families.map(|f| vk::DeviceQueueCreateInfo::default().queue_family_index(f).queue_priorities(&pri));
            let mut ext = ext.to_vec();
            if level.is_some() {
                qs[0] = qs[0].push_next(&mut g);
                ext.push(ash::khr::global_priority::NAME.as_ptr());
            }
            let mut f13 = vk::PhysicalDeviceVulkan13Features::default().synchronization2(true);
            unsafe { inst.create_device(phys, &vk::DeviceCreateInfo::default().queue_create_infos(&qs).enabled_extension_names(&ext).push_next(&mut f13), None) }
        };
        let tries = [Some(vk::QueueGlobalPriorityKHR::REALTIME), Some(vk::QueueGlobalPriorityKHR::HIGH), None];
        let mut made = Err(vk::Result::ERROR_UNKNOWN);
        for l in tries {
            made = make(l);
            if std::env::var_os("DBG").is_some() { eprintln!("DBG priority {l:?}: {:?}", made.as_ref().map(|_| ()).map_err(|e| *e)); }
            if made.is_ok() {
                break;
            }
        }
        let dev = vke(made, "vkCreateDevice")?;
        let queues = families.map(|f| unsafe { dev.get_device_queue(f, 0) });
        let vqi = video_queue::Instance::new(&entry, &inst);
        let vq = video_queue::Device::new(&inst, &dev);
        let ve = video_encode_queue::Device::new(&inst, &dev);
        let memfd = external_memory_fd::Device::new(&inst, &dev);

        // できること
        let prof = profile();
        let mut h264 = vk::VideoEncodeH264CapabilitiesKHR::default();
        let mut enc = vk::VideoEncodeCapabilitiesKHR::default();
        let mut caps = vk::VideoCapabilitiesKHR::default().push_next(&mut h264).push_next(&mut enc);
        ok(unsafe { (vqi.fp().get_physical_device_video_capabilities_khr)(phys, prof, &mut caps) }, "vkGetPhysicalDeviceVideoCapabilitiesKHR")?;
        let std = caps.std_header_version;
        let (gran, max) = (caps.picture_access_granularity, caps.max_coded_extent);
        let align = |n: u32, a: u32| n.div_ceil(a.max(16)) * a.max(16);
        let coded = (align(want.size.0, gran.width), align(want.size.1, gran.height));
        if coded.0 > max.width || coded.1 > max.height {
            return Err(format!("{}x{} is too large to encode (up to {}x{})", want.size.0, want.size.1, max.width, max.height));
        }
        // いちばん多いときも同じなら CBR (配信)、そうでなければ VBR
        let vbr = want.rate.1 > want.rate.0;
        let mode = if vbr { vk::VideoEncodeRateControlModeFlagsKHR::VBR } else { vk::VideoEncodeRateControlModeFlagsKHR::CBR };
        if !enc.rate_control_modes.contains(mode) {
            return Err(format!("this GPU has no {mode:?}"));
        }
        let want = Want { quality: want.quality.min(enc.max_quality_levels.saturating_sub(1)), ..want };
        let level = h264.max_level_idc;

        // 命令を入れるもの
        let mut cmds = [vk::CommandBuffer::null(); 2];
        let mut fences = [vk::Fence::null(); 2];
        for i in 0..2 {
            let pool = vk::CommandPoolCreateInfo::default().queue_family_index(families[i]).flags(vk::CommandPoolCreateFlags::RESET_COMMAND_BUFFER);
            let pool = vke(unsafe { dev.create_command_pool(&pool, None) }, "vkCreateCommandPool")?;
            let info = vk::CommandBufferAllocateInfo::default().command_pool(pool).command_buffer_count(1);
            cmds[i] = vke(unsafe { dev.allocate_command_buffers(&info) }, "vkAllocateCommandBuffers")?[0];
            fences[i] = vke(unsafe { dev.create_fence(&vk::FenceCreateInfo::default(), None) }, "vkCreateFence")?;
        }

        // 動画の仕事場
        let info = vk::VideoSessionCreateInfoKHR::default()
            .queue_family_index(families[1])
            .video_profile(prof)
            .picture_format(NV12)
            .max_coded_extent(vk::Extent2D { width: coded.0, height: coded.1 })
            .reference_picture_format(NV12)
            .max_dpb_slots(2)
            .max_active_reference_pictures(1)
            .std_header_version(&std);
        let mut session = vk::VideoSessionKHR::null();
        ok(unsafe { (vq.fp().create_video_session_khr)(dev.handle(), &info, std::ptr::null(), &mut session) }, "vkCreateVideoSessionKHR")?;
        let mut n = 0;
        let reqs = vq.fp().get_video_session_memory_requirements_khr;
        ok(unsafe { reqs(dev.handle(), session, &mut n, std::ptr::null_mut()) }, "vkGetVideoSessionMemoryRequirementsKHR")?;
        let mut req = vec![vk::VideoSessionMemoryRequirementsKHR::default(); n as usize];
        ok(unsafe { reqs(dev.handle(), session, &mut n, req.as_mut_ptr()) }, "vkGetVideoSessionMemoryRequirementsKHR")?;
        let mut binds = vec![];
        for r in &req {
            let m = &r.memory_requirements;
            let mem = alloc(&dev, &types, m, vk::MemoryPropertyFlags::DEVICE_LOCAL)?;
            binds.push(vk::BindVideoSessionMemoryInfoKHR::default().memory_bind_index(r.memory_bind_index).memory(mem).memory_size(m.size));
        }
        ok(unsafe { (vq.fp().bind_video_session_memory_khr)(dev.handle(), session, binds.len() as u32, binds.as_ptr()) }, "vkBindVideoSessionMemoryKHR")?;
        let params = params(&dev, &vq, session, &want, coded, level)?;
        let (sps, pps) = headers(&dev, &ve, params)?;

        // 絵とバッファ
        let list = [*prof];
        let mut list = vk::VideoProfileListInfoKHR::default().profiles(&list);
        let desk_len = (want.size.0 * want.size.1) as usize;
        let host = vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT;
        let storage = vk::BufferUsageFlags::STORAGE_BUFFER;
        let desk = buffer(&dev, &types, vk::BufferCreateInfo::default().size((desk_len as u64 + 4096) * 4).usage(storage), host)?;
        let nv12 = vk::BufferCreateInfo::default().size((coded.0 * coded.1) as u64 * 3 / 2).usage(storage | vk::BufferUsageFlags::TRANSFER_SRC);
        let nv12 = buffer(&dev, &types, nv12, vk::MemoryPropertyFlags::DEVICE_LOCAL)?;
        let bits = vk::BufferCreateInfo::default().size(BITS).usage(vk::BufferUsageFlags::VIDEO_ENCODE_DST_KHR).push_next(&mut list);
        let bits = buffer(&dev, &types, bits, host | vk::MemoryPropertyFlags::HOST_CACHED)?;
        let base = vk::ImageCreateInfo::default()
            .image_type(vk::ImageType::TYPE_2D)
            .format(NV12)
            .extent(vk::Extent3D { width: coded.0, height: coded.1, depth: 1 })
            .mip_levels(1)
            .array_layers(1)
            .samples(vk::SampleCountFlags::TYPE_1)
            .tiling(vk::ImageTiling::OPTIMAL);
        let usage = vk::ImageUsageFlags::VIDEO_ENCODE_SRC_KHR | vk::ImageUsageFlags::TRANSFER_DST;
        let mut pics = vec![];
        for _ in 0..PICS {
            let info = base.usage(usage).sharing_mode(vk::SharingMode::CONCURRENT).queue_family_indices(&families).push_next(&mut list);
            pics.push((image(&dev, &types, info, 1)?.0[0], false));
        }
        let info = base.usage(vk::ImageUsageFlags::VIDEO_ENCODE_DPB_KHR).array_layers(2).push_next(&mut list);
        let dpb = image(&dev, &types, info, 2)?.0;
        let info = base.format(vk::Format::B8G8R8A8_UNORM).extent(vk::Extent3D { width: 1, height: 1, depth: 1 }).usage(vk::ImageUsageFlags::SAMPLED);
        let none = image(&dev, &types, info, 1)?.0[0];

        // 重ねるシェーダー
        let kinds = [vk::DescriptorType::STORAGE_BUFFER, vk::DescriptorType::SAMPLED_IMAGE, vk::DescriptorType::STORAGE_BUFFER];
        let b: Vec<_> = (0..3).map(|i| vk::DescriptorSetLayoutBinding::default().binding(i as u32).descriptor_type(kinds[i]).descriptor_count(1).stage_flags(vk::ShaderStageFlags::COMPUTE)).collect();
        let dl = [vke(unsafe { dev.create_descriptor_set_layout(&vk::DescriptorSetLayoutCreateInfo::default().bindings(&b), None) }, "vkCreateDescriptorSetLayout")?];
        let push = [vk::PushConstantRange { stage_flags: vk::ShaderStageFlags::COMPUTE, offset: 0, size: 64 }];
        let layout = vk::PipelineLayoutCreateInfo::default().set_layouts(&dl).push_constant_ranges(&push);
        let layout = vke(unsafe { dev.create_pipeline_layout(&layout, None) }, "vkCreatePipelineLayout")?;
        let code = ash::util::read_spv(&mut std::io::Cursor::new(include_bytes!("../../src/shader/mix.spv"))).map_err(|e| e.to_string())?;
        let module = vke(unsafe { dev.create_shader_module(&vk::ShaderModuleCreateInfo::default().code(&code), None) }, "vkCreateShaderModule")?;
        let stage = vk::PipelineShaderStageCreateInfo::default().stage(vk::ShaderStageFlags::COMPUTE).module(module).name(c"main");
        let info = [vk::ComputePipelineCreateInfo::default().stage(stage).layout(layout)];
        let pipe = unsafe { dev.create_compute_pipelines(vk::PipelineCache::null(), &info, None) }.map_err(|e| format!("vkCreateComputePipelines: {:?}", e.1))?[0];
        let sizes = [(kinds[0], 2), (kinds[1], 1)].map(|(ty, n)| vk::DescriptorPoolSize { ty, descriptor_count: n });
        let pool = vke(unsafe { dev.create_descriptor_pool(&vk::DescriptorPoolCreateInfo::default().max_sets(1).pool_sizes(&sizes), None) }, "vkCreateDescriptorPool")?;
        let set = vke(unsafe { dev.allocate_descriptor_sets(&vk::DescriptorSetAllocateInfo::default().descriptor_pool(pool).set_layouts(&dl)) }, "vkAllocateDescriptorSets")?[0];
        for (i, b) in [(0, &desk), (2, &nv12)] {
            let info = [vk::DescriptorBufferInfo { buffer: b.buf, offset: 0, range: vk::WHOLE_SIZE }];
            unsafe { dev.update_descriptor_sets(&[vk::WriteDescriptorSet::default().dst_set(set).dst_binding(i).descriptor_type(kinds[0]).buffer_info(&info)], &[]) };
        }

        // 何バイト書いたかを聞くもの
        let mut fb = vk::QueryPoolVideoEncodeFeedbackCreateInfoKHR::default()
            .encode_feedback_flags(vk::VideoEncodeFeedbackFlagsKHR::BITSTREAM_BUFFER_OFFSET | vk::VideoEncodeFeedbackFlagsKHR::BITSTREAM_BYTES_WRITTEN);
        // (profile のつながりのうしろに付けるので、別に作る)
        let mut own = *profile();
        let query = vk::QueryPoolCreateInfo::default().query_type(vk::QueryType::VIDEO_ENCODE_FEEDBACK_KHR).query_count(1).push_next(&mut own).push_next(&mut fb);
        let query = vke(unsafe { dev.create_query_pool(&query, None) }, "vkCreateQueryPool")?;

        let name = props.device_name_as_c_str().map_or(String::new(), |s| s.to_string_lossy().into_owned());
        let mut g = Gpu {
            _entry: entry,
            _inst: inst,
            dev,
            vq,
            ve,
            memfd,
            types,
            families,
            queues,
            cmds,
            fences,
            name,
            want,
            coded,
            desk,
            desk_len,
            nv12,
            bits,
            pics: pics.try_into().ok().unwrap(),
            none,
            dpb: [dpb[0], dpb[1]],
            below: HashMap::new(),
            pipe,
            layout,
            set,
            query,
            session,
            params,
            mode,
            n: 0,
            idr: 0,
            slot: 0,
            begun: false,
            sps,
            pps,
        };
        // 下に敷くものがないときの 1 点を、読める形に
        g.run(0, |g, c| g.turn(c, g.none.image, vk::ImageLayout::UNDEFINED, vk::ImageLayout::GENERAL, None, 1))?;
        Ok(g)
    }

    /// 重ねる前の aiwm の絵と、そのうしろにカーソルの絵
    pub fn desk(&mut self) -> (&mut [u32], &mut [u32]) {
        let all = unsafe { std::slice::from_raw_parts_mut(self.desk.map as *mut u32, self.desk_len + 4096) };
        all.split_at_mut(self.desk_len)
    }

    /// 命令を 1 組ためて、出して、終わるまで待つ
    fn run(&mut self, q: usize, f: impl FnOnce(&mut Gpu, vk::CommandBuffer)) -> Res<()> {
        let (c, fence) = (self.cmds[q], self.fences[q]);
        unsafe {
            vke(self.dev.begin_command_buffer(c, &vk::CommandBufferBeginInfo::default().flags(vk::CommandBufferUsageFlags::ONE_TIME_SUBMIT)), "vkBeginCommandBuffer")?;
            f(self, c);
            vke(self.dev.end_command_buffer(c), "vkEndCommandBuffer")?;
            vke(self.dev.queue_submit(self.queues[q], &[vk::SubmitInfo::default().command_buffers(&[c])], fence), "vkQueueSubmit")?;
            vke(self.dev.wait_for_fences(&[fence], true, 2_000_000_000), "waiting for the GPU")?;
            vke(self.dev.reset_fences(&[fence]), "vkResetFences")
        }
    }

    /// 絵の置きかたを変える (from はよそのキューから受けとるとき)
    fn turn(&self, c: vk::CommandBuffer, image: vk::Image, old: vk::ImageLayout, new: vk::ImageLayout, from: Option<(u32, u32)>, layers: u32) {
        let (a, b) = from.unwrap_or((vk::QUEUE_FAMILY_IGNORED, vk::QUEUE_FAMILY_IGNORED));
        let rw = vk::AccessFlags2::MEMORY_READ | vk::AccessFlags2::MEMORY_WRITE;
        let range = vk::ImageSubresourceRange { aspect_mask: vk::ImageAspectFlags::COLOR, base_mip_level: 0, level_count: 1, base_array_layer: 0, layer_count: layers };
        let b = [vk::ImageMemoryBarrier2::default()
            .src_stage_mask(ALL)
            .src_access_mask(rw)
            .dst_stage_mask(ALL)
            .dst_access_mask(rw)
            .old_layout(old)
            .new_layout(new)
            .src_queue_family_index(a)
            .dst_queue_family_index(b)
            .image(image)
            .subresource_range(range)];
        unsafe { self.dev.cmd_pipeline_barrier2(c, &vk::DependencyInfo::default().image_memory_barriers(&b)) };
    }

    fn settle(&self, c: vk::CommandBuffer) {
        let rw = vk::AccessFlags2::MEMORY_READ | vk::AccessFlags2::MEMORY_WRITE;
        let b = [vk::MemoryBarrier2::default().src_stage_mask(ALL).src_access_mask(rw).dst_stage_mask(ALL | vk::PipelineStageFlags2::HOST).dst_access_mask(rw | vk::AccessFlags2::HOST_READ)];
        unsafe { self.dev.cmd_pipeline_barrier2(c, &vk::DependencyInfo::default().memory_barriers(&b)) };
    }

    /// よそのバッファを、番号で使えるようにする
    pub fn import(&mut self, n: u32, fd: OwnedFd, f: &Foreign) -> Res<()> {
        let form = format(f.fourcc).ok_or_else(|| format!("unknown format {}", String::from_utf8_lossy(&f.fourcc.to_le_bytes())))?;
        let kind = vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT;
        let planes = [vk::SubresourceLayout { offset: f.offset as u64, row_pitch: f.stride as u64, ..Default::default() }];
        let mut modi = vk::ImageDrmFormatModifierExplicitCreateInfoEXT::default().drm_format_modifier(f.modifier).plane_layouts(&planes);
        let mut ext = vk::ExternalMemoryImageCreateInfo::default().handle_types(kind);
        let info = vk::ImageCreateInfo::default()
            .image_type(vk::ImageType::TYPE_2D)
            .format(form)
            .extent(vk::Extent3D { width: f.size.0, height: f.size.1, depth: 1 })
            .mip_levels(1)
            .array_layers(1)
            .samples(vk::SampleCountFlags::TYPE_1)
            .tiling(vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT)
            .usage(vk::ImageUsageFlags::SAMPLED)
            .push_next(&mut modi)
            .push_next(&mut ext);
        let image = vke(unsafe { self.dev.create_image(&info, None) }, "vkCreateImage (dma-buf)")?;
        let req = unsafe { self.dev.get_image_memory_requirements(image) };
        let mut fp = vk::MemoryFdPropertiesKHR::default();
        vke(unsafe { self.memfd.get_memory_fd_properties(kind, fd.as_raw_fd(), &mut fp) }, "vkGetMemoryFdPropertiesKHR")?;
        let ty = pick(&self.types, req.memory_type_bits & fp.memory_type_bits, vk::MemoryPropertyFlags::empty()).ok_or("no memory type for the dma-buf")?;
        let mut ded = vk::MemoryDedicatedAllocateInfo::default().image(image);
        let raw = fd.into_raw_fd();
        let mut imp = vk::ImportMemoryFdInfoKHR::default().handle_type(kind).fd(raw);
        let info = vk::MemoryAllocateInfo::default().allocation_size(req.size).memory_type_index(ty).push_next(&mut ded).push_next(&mut imp);
        let mem = unsafe { self.dev.allocate_memory(&info, None) }.map_err(|e| {
            unsafe { libc::close(raw) };
            format!("importing the dma-buf: {e:?}")
        })?;
        vke(unsafe { self.dev.bind_image_memory(image, mem, 0) }, "vkBindImageMemory")?;
        let view = view(&self.dev, image, form, 0)?;
        self.forget(n);
        self.below.insert(n, Img { image, mem, view });
        Ok(())
    }

    pub fn forget(&mut self, n: u32) {
        if let Some(b) = self.below.remove(&n) {
            unsafe {
                self.dev.destroy_image_view(b.view, None);
                self.dev.destroy_image(b.image, None);
                self.dev.free_memory(b.mem, None);
            }
        }
    }

    /// desk() の絵と、下のバッファと、カーソルを重ねて、pic 枚目に置く
    pub fn mix(&mut self, pic: usize, l: &Layers) -> Res<()> {
        let below = self.below.get(&l.below).copied();
        let info = [vk::DescriptorImageInfo::default().image_view(below.unwrap_or(self.none).view).image_layout(vk::ImageLayout::GENERAL)];
        unsafe { self.dev.update_descriptor_sets(&[vk::WriteDescriptorSet::default().dst_set(self.set).dst_binding(1).descriptor_type(vk::DescriptorType::SAMPLED_IMAGE).image_info(&info)], &[]) };
        let (s, d) = (self.want.size, self.coded);
        let push = [
            s.0 as i32, s.1 as i32, d.0 as i32, d.1 as i32, l.dst.0, l.dst.1, l.dst.2, l.dst.3, l.src.0, l.src.1, l.cursor.0, l.cursor.1, l.cursor_size.0, l.cursor_size.1, self.desk_len as i32,
            below.is_some() as i32,
        ];
        let push: Vec<u8> = push.iter().flat_map(|v| v.to_ne_bytes()).collect();
        let image = self.pics[pic].0.image;
        self.run(0, |g, c| unsafe {
            let (own, out) = (g.families[0], vk::QUEUE_FAMILY_FOREIGN_EXT);
            let keep = vk::ImageLayout::GENERAL;
            if let Some(b) = below {
                g.turn(c, b.image, keep, keep, Some((out, own)), 1);
            }
            g.turn(c, image, vk::ImageLayout::UNDEFINED, vk::ImageLayout::TRANSFER_DST_OPTIMAL, None, 1);
            g.dev.cmd_bind_pipeline(c, vk::PipelineBindPoint::COMPUTE, g.pipe);
            g.dev.cmd_bind_descriptor_sets(c, vk::PipelineBindPoint::COMPUTE, g.layout, 0, &[g.set], &[]);
            g.dev.cmd_push_constants(c, g.layout, vk::ShaderStageFlags::COMPUTE, 0, &push);
            g.dev.cmd_dispatch(c, d.0.div_ceil(32), d.1.div_ceil(16), 1);
            g.settle(c);
            let plane = |aspect, offset: u32, w, h| {
                vk::BufferImageCopy::default()
                    .buffer_offset(offset as u64)
                    .image_subresource(vk::ImageSubresourceLayers { aspect_mask: aspect, mip_level: 0, base_array_layer: 0, layer_count: 1 })
                    .image_extent(vk::Extent3D { width: w, height: h, depth: 1 })
            };
            let r = [plane(vk::ImageAspectFlags::PLANE_0, 0, d.0, d.1), plane(vk::ImageAspectFlags::PLANE_1, d.0 * d.1, d.0 / 2, d.1 / 2)];
            g.dev.cmd_copy_buffer_to_image(c, g.nv12.buf, image, vk::ImageLayout::TRANSFER_DST_OPTIMAL, &r);
            if let Some(b) = below {
                g.turn(c, b.image, keep, keep, Some((own, out)), 1);
            }
        })?;
        self.pics[pic].1 = true;
        Ok(())
    }

    /// pic 枚目を H.264 にする: (NAL ごとに長さを前につけたもの, I フレームか)
    pub fn encode(&mut self, pic: usize) -> Res<(Vec<u8>, bool)> {
        let key = self.n == 0;
        let (fresh, begun) = (std::mem::take(&mut self.pics[pic].1), self.begun);
        let src = self.pics[pic].0;
        let (cur, old) = (self.slot, 1 - self.slot);
        let extent = vk::Extent2D { width: self.coded.0, height: self.coded.1 };
        let want = self.want;
        let n = self.n;
        let idr = self.idr;
        self.run(1, |g, c| unsafe {
            g.dev.cmd_reset_query_pool(c, g.query, 0, 1);
            g.settle(c);
            if fresh {
                g.turn(c, src.image, vk::ImageLayout::TRANSFER_DST_OPTIMAL, vk::ImageLayout::VIDEO_ENCODE_SRC_KHR, None, 1);
            }
            if !begun {
                g.turn(c, g.dpb[0].image, vk::ImageLayout::UNDEFINED, vk::ImageLayout::VIDEO_ENCODE_DPB_KHR, None, 2);
            }
            let res = |view| vk::VideoPictureResourceInfoKHR::default().coded_extent(extent).image_view_binding(view);
            let (rcur, rold) = (res(g.dpb[cur].view), res(g.dpb[old].view));
            let info = |n: u32| StdVideoEncodeH264ReferenceInfo {
                flags: zeroed(),
                primary_pic_type: if n == 0 { StdVideoH264PictureType_STD_VIDEO_H264_PICTURE_TYPE_IDR } else { StdVideoH264PictureType_STD_VIDEO_H264_PICTURE_TYPE_P },
                FrameNum: n,
                PicOrderCnt: 2 * n as i32,
                long_term_pic_num: 0,
                long_term_frame_idx: 0,
                temporal_id: 0,
            };
            let (icur, iold) = (info(n), info(n.wrapping_sub(1)));
            let mut dcur = vk::VideoEncodeH264DpbSlotInfoKHR::default().std_reference_info(&icur);
            let mut dold = vk::VideoEncodeH264DpbSlotInfoKHR::default().std_reference_info(&iold);
            let setup = vk::VideoReferenceSlotInfoKHR::default().slot_index(cur as i32).picture_resource(&rcur).push_next(&mut dcur);
            let refs = [vk::VideoReferenceSlotInfoKHR::default().slot_index(old as i32).picture_resource(&rold).push_next(&mut dold)];
            // これから書く枚は、まだ番号がない (-1)
            let mut bound = vec![setup.slot_index(-1)];
            if !key {
                bound.push(refs[0]);
            }

            // H.264 のほうの層も、空でもつないでおく。ないと NVIDIA がことわる (vkEndCommandBuffer が INVALID_VIDEO_STD_PARAMETERS)
            let mut li = vk::VideoEncodeH264RateControlLayerInfoKHR::default();
            let layer = vk::VideoEncodeRateControlLayerInfoKHR::default().average_bitrate(want.rate.0).max_bitrate(want.rate.1);
            let layers = [layer.frame_rate_numerator(want.fps).frame_rate_denominator(1).push_next(&mut li)];
            let gop = || {
                vk::VideoEncodeH264RateControlInfoKHR::default()
                    .flags(vk::VideoEncodeH264RateControlFlagsKHR::REGULAR_GOP | vk::VideoEncodeH264RateControlFlagsKHR::REFERENCE_PATTERN_FLAT)
                    .gop_frame_count(want.gop)
                    .idr_period(want.gop)
                    .temporal_layer_count(1)
            };
            let rate = || vk::VideoEncodeRateControlInfoKHR::default().rate_control_mode(g.mode).layers(&layers).virtual_buffer_size_in_ms(1000).initial_virtual_buffer_size_in_ms(500);
            let (mut g1, mut g2) = (gop(), gop());
            let (mut r1, mut r2) = (rate(), rate());
            let mut begin = vk::VideoBeginCodingInfoKHR::default().video_session(g.session).video_session_parameters(g.params).reference_slots(&bound);
            if begun {
                begin = begin.push_next(&mut g1).push_next(&mut r1);
            }
            (g.vq.fp().cmd_begin_video_coding_khr)(c, &begin);
            if !begun {
                let mut q = vk::VideoEncodeQualityLevelInfoKHR::default().quality_level(want.quality);
                let flags = vk::VideoCodingControlFlagsKHR::RESET | vk::VideoCodingControlFlagsKHR::ENCODE_RATE_CONTROL | vk::VideoCodingControlFlagsKHR::ENCODE_QUALITY_LEVEL;
                let ctl = vk::VideoCodingControlInfoKHR::default().flags(flags).push_next(&mut q).push_next(&mut g2).push_next(&mut r2);
                (g.vq.fp().cmd_control_video_coding_khr)(c, &ctl);
            }

            let mut lists: StdVideoEncodeH264ReferenceListsInfo = zeroed();
            lists.RefPicList0 = [0xff; 32];
            lists.RefPicList1 = [0xff; 32];
            if !key {
                lists.RefPicList0[0] = old as u8;
            }
            let mut pi: StdVideoEncodeH264PictureInfo = zeroed();
            pi.flags.set_IdrPicFlag(key as u32);
            pi.flags.set_is_reference(1);
            pi.idr_pic_id = idr;
            pi.primary_pic_type = icur.primary_pic_type;
            pi.frame_num = n;
            pi.PicOrderCnt = icur.PicOrderCnt;
            pi.pRefLists = &lists;
            let mut sh: StdVideoEncodeH264SliceHeader = zeroed();
            sh.slice_type = if key { StdVideoH264SliceType_STD_VIDEO_H264_SLICE_TYPE_I } else { StdVideoH264SliceType_STD_VIDEO_H264_SLICE_TYPE_P };
            let slices = [vk::VideoEncodeH264NaluSliceInfoKHR::default().std_slice_header(&sh)];
            let mut h264 = vk::VideoEncodeH264PictureInfoKHR::default().nalu_slice_entries(&slices).std_picture_info(&pi);
            let mut enc = vk::VideoEncodeInfoKHR::default()
                .dst_buffer(g.bits.buf)
                .dst_buffer_range(BITS)
                .src_picture_resource(res(src.view))
                .setup_reference_slot(&setup)
                .push_next(&mut h264);
            if !key {
                enc = enc.reference_slots(&refs);
            }
            g.dev.cmd_begin_query(c, g.query, 0, vk::QueryControlFlags::empty());
            (g.ve.fp().cmd_encode_video_khr)(c, &enc);
            g.dev.cmd_end_query(c, g.query, 0);
            (g.vq.fp().cmd_end_video_coding_khr)(c, &vk::VideoEndCodingInfoKHR::default());
            g.settle(c);
        })?;
        let mut out = [[0u32; 3]];
        vke(unsafe { self.dev.get_query_pool_results(self.query, 0, &mut out, vk::QueryResultFlags::WAIT | vk::QueryResultFlags::WITH_STATUS_KHR) }, "vkGetQueryPoolResults")?;
        let [at, len, status] = out[0];
        if status as i32 != vk::QueryResultStatusKHR::COMPLETE.as_raw() || (at + len) as u64 > BITS {
            return Err(format!("the encoder failed (status {})", status as i32));
        }
        self.begun = true;
        self.slot = old;
        self.n += 1;
        if self.n == want.gop {
            self.n = 0;
            self.idr = (self.idr + 1) & 1;
        }
        let raw = unsafe { std::slice::from_raw_parts(self.bits.map.add(at as usize), len as usize) };
        let mut v = Vec::with_capacity(raw.len() + 16);
        for n in nals(raw).into_iter().filter(|n| !matches!(n[0] & 31, 7..=9)) {
            v.extend((n.len() as u32).to_be_bytes());
            v.extend(n);
        }
        Ok((v, key))
    }
}

fn pick(types: &vk::PhysicalDeviceMemoryProperties, bits: u32, want: vk::MemoryPropertyFlags) -> Option<u32> {
    (0..types.memory_type_count).find(|&i| bits & 1 << i != 0 && types.memory_types[i as usize].property_flags.contains(want))
}

fn alloc(dev: &Device, types: &vk::PhysicalDeviceMemoryProperties, r: &vk::MemoryRequirements, want: vk::MemoryPropertyFlags) -> Res<vk::DeviceMemory> {
    let less = want & !(vk::MemoryPropertyFlags::HOST_CACHED | vk::MemoryPropertyFlags::DEVICE_LOCAL);
    let ty = pick(types, r.memory_type_bits, want).or_else(|| pick(types, r.memory_type_bits, less)).ok_or("no memory type")?;
    vke(unsafe { dev.allocate_memory(&vk::MemoryAllocateInfo::default().allocation_size(r.size).memory_type_index(ty), None) }, "vkAllocateMemory")
}

fn buffer(dev: &Device, types: &vk::PhysicalDeviceMemoryProperties, info: vk::BufferCreateInfo, want: vk::MemoryPropertyFlags) -> Res<Buf> {
    let buf = vke(unsafe { dev.create_buffer(&info, None) }, "vkCreateBuffer")?;
    let mem = alloc(dev, types, &unsafe { dev.get_buffer_memory_requirements(buf) }, want)?;
    vke(unsafe { dev.bind_buffer_memory(buf, mem, 0) }, "vkBindBufferMemory")?;
    let map = match want.contains(vk::MemoryPropertyFlags::HOST_VISIBLE) {
        true => vke(unsafe { dev.map_memory(mem, 0, vk::WHOLE_SIZE, vk::MemoryMapFlags::empty()) }, "vkMapMemory")? as *mut u8,
        false => std::ptr::null_mut(),
    };
    Ok(Buf { buf, map })
}

fn view(dev: &Device, image: vk::Image, format: vk::Format, layer: u32) -> Res<vk::ImageView> {
    let range = vk::ImageSubresourceRange { aspect_mask: vk::ImageAspectFlags::COLOR, base_mip_level: 0, level_count: 1, base_array_layer: layer, layer_count: 1 };
    let info = vk::ImageViewCreateInfo::default().image(image).view_type(vk::ImageViewType::TYPE_2D).format(format).subresource_range(range);
    vke(unsafe { dev.create_image_view(&info, None) }, "vkCreateImageView")
}

/// 絵を 1 つ作って、layers 枚それぞれの見かたをつける
fn image(dev: &Device, types: &vk::PhysicalDeviceMemoryProperties, info: vk::ImageCreateInfo, layers: u32) -> Res<(Vec<Img>,)> {
    let image = vke(unsafe { dev.create_image(&info, None) }, "vkCreateImage")?;
    let mem = alloc(dev, types, &unsafe { dev.get_image_memory_requirements(image) }, vk::MemoryPropertyFlags::DEVICE_LOCAL)?;
    vke(unsafe { dev.bind_image_memory(image, mem, 0) }, "vkBindImageMemory")?;
    let v: Res<Vec<Img>> = (0..layers).map(|l| Ok(Img { image, mem, view: view(dev, image, info.format, l)? })).collect();
    Ok((v?,))
}

/// SPS と PPS (絵の大きさ、色、速さ)
fn params(dev: &Device, vq: &video_queue::Device, session: vk::VideoSessionKHR, want: &Want, coded: (u32, u32), max: StdVideoH264LevelIdc) -> Res<vk::VideoSessionParametersKHR> {
    let mut vui: StdVideoH264SequenceParameterSetVui = unsafe { zeroed() };
    vui.flags.set_video_signal_type_present_flag(1);
    vui.flags.set_color_description_present_flag(1);
    vui.flags.set_timing_info_present_flag(1);
    vui.flags.set_fixed_frame_rate_flag(1);
    vui.flags.set_bitstream_restriction_flag(1);
    vui.video_format = 5;
    (vui.colour_primaries, vui.transfer_characteristics, vui.matrix_coefficients) = (1, 1, 1);
    (vui.num_units_in_tick, vui.time_scale) = (1, want.fps * 2);
    vui.max_dec_frame_buffering = 1;
    // その大きさと速さに足りる level (1 秒のマクロブロックの数から)
    let mbs = (coded.0 / 16) as u64 * (coded.1 / 16) as u64;
    let level = match (mbs, mbs * want.fps as u64) {
        (..=8192, ..=245_760) => StdVideoH264LevelIdc_STD_VIDEO_H264_LEVEL_IDC_4_1,
        (..=8704, ..=522_240) => StdVideoH264LevelIdc_STD_VIDEO_H264_LEVEL_IDC_4_2,
        (..=36864, ..=983_040) => StdVideoH264LevelIdc_STD_VIDEO_H264_LEVEL_IDC_5_1,
        _ => StdVideoH264LevelIdc_STD_VIDEO_H264_LEVEL_IDC_5_2,
    };
    let mut sps: StdVideoH264SequenceParameterSet = unsafe { zeroed() };
    sps.flags.set_direct_8x8_inference_flag(1);
    sps.flags.set_frame_mbs_only_flag(1);
    sps.flags.set_vui_parameters_present_flag(1);
    sps.flags.set_frame_cropping_flag((coded != want.size) as u32);
    sps.profile_idc = StdVideoH264ProfileIdc_STD_VIDEO_H264_PROFILE_IDC_HIGH;
    sps.level_idc = level.min(max);
    sps.chroma_format_idc = StdVideoH264ChromaFormatIdc_STD_VIDEO_H264_CHROMA_FORMAT_IDC_420;
    sps.log2_max_frame_num_minus4 = 4;
    sps.pic_order_cnt_type = StdVideoH264PocType_STD_VIDEO_H264_POC_TYPE_0;
    sps.log2_max_pic_order_cnt_lsb_minus4 = 4;
    sps.max_num_ref_frames = 1;
    sps.pic_width_in_mbs_minus1 = coded.0 / 16 - 1;
    sps.pic_height_in_map_units_minus1 = coded.1 / 16 - 1;
    sps.frame_crop_right_offset = (coded.0 - want.size.0) / 2;
    sps.frame_crop_bottom_offset = (coded.1 - want.size.1) / 2;
    sps.pSequenceParameterSetVui = &vui;
    let mut pps: StdVideoH264PictureParameterSet = unsafe { zeroed() };
    pps.flags.set_transform_8x8_mode_flag(1);
    pps.flags.set_entropy_coding_mode_flag(1);
    pps.flags.set_deblocking_filter_control_present_flag(1);
    let (s, p) = ([sps], [pps]);
    let add = vk::VideoEncodeH264SessionParametersAddInfoKHR::default().std_sp_ss(&s).std_pp_ss(&p);
    let mut h = vk::VideoEncodeH264SessionParametersCreateInfoKHR::default().max_std_sps_count(1).max_std_pps_count(1).parameters_add_info(&add);
    let mut q = vk::VideoEncodeQualityLevelInfoKHR::default().quality_level(want.quality);
    let info = vk::VideoSessionParametersCreateInfoKHR::default().video_session(session).push_next(&mut h).push_next(&mut q);
    let mut out = vk::VideoSessionParametersKHR::null();
    ok(unsafe { (vq.fp().create_video_session_parameters_khr)(dev.handle(), &info, std::ptr::null(), &mut out) }, "vkCreateVideoSessionParametersKHR")?;
    Ok(out)
}

/// 書いたとおりの SPS と PPS をもらう (GPU が直すことがある)
fn headers(dev: &Device, ve: &video_encode_queue::Device, params: vk::VideoSessionParametersKHR) -> Res<(Vec<u8>, Vec<u8>)> {
    let mut h = vk::VideoEncodeH264SessionParametersGetInfoKHR::default().write_std_sps(true).write_std_pps(true);
    let info = vk::VideoEncodeSessionParametersGetInfoKHR::default().video_session_parameters(params).push_next(&mut h);
    let mut b = vec![0u8; 4096];
    let mut n = b.len();
    let get = ve.fp().get_encoded_video_session_parameters_khr;
    ok(unsafe { get(dev.handle(), &info, std::ptr::null_mut(), &mut n, b.as_mut_ptr() as *mut _) }, "vkGetEncodedVideoSessionParametersKHR")?;
    let all = nals(&b[..n]);
    let find = |k: u8| all.iter().find(|x| x[0] & 31 == k).map(|x| x.to_vec()).ok_or("the GPU gave no SPS or PPS");
    Ok((find(7)?, find(8)?))
}
