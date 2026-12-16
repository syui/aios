// 画面なしの Vulkan: 計算のシェーダで絵と数を作り、それを貼った三角形を 1280x720 に描いて、CPU に読みもどした中身の FNV-1a を
// 出す。同じ GPU と同じドライバなら、OS がちがっても同じ数になる (test/nvidia-gpu.sh が Linux と比べる)。
//   test/nvidia-draw/build.sh OUT; OUT [コマ数] [絵を書く PPM のファイル]
#include <dlfcn.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/mman.h>
#include <time.h>
#define VK_NO_PROTOTYPES
#include <vulkan/vulkan.h>
#include "fill.comp.h"
#include "tri.frag.h"
#include "tri.vert.h"
enum { W = 1280, H = 720, T = 256, TRIANGLES = 4000, IMAGE = W * H * 4, NUMBERS = T * T * 4, AHEAD = 3 };

#define FUNCS(X) X(EnumeratePhysicalDevices) X(GetPhysicalDeviceProperties2) X(GetPhysicalDeviceMemoryProperties) X(GetPhysicalDeviceQueueFamilyProperties) \
  X(EnumerateDeviceExtensionProperties) X(CreateDevice) X(GetDeviceQueue) X(CreateBuffer) X(GetBufferMemoryRequirements) X(AllocateMemory) X(BindBufferMemory) \
  X(MapMemory) X(CreateImage) X(GetImageMemoryRequirements) X(BindImageMemory) X(CreateImageView) X(CreateSampler) X(CreateShaderModule) \
  X(CreateDescriptorSetLayout) X(CreatePipelineLayout) X(CreateComputePipelines) X(CreateGraphicsPipelines) X(CreateDescriptorPool) \
  X(AllocateDescriptorSets) X(UpdateDescriptorSets) X(CreateCommandPool) X(AllocateCommandBuffers) X(BeginCommandBuffer) X(EndCommandBuffer) \
  X(CmdPipelineBarrier) X(CmdBindPipeline) X(CmdBindDescriptorSets) X(CmdPushConstants) X(CmdDispatch) X(CmdBeginRenderPass) X(CmdEndRenderPass) \
  X(CmdDraw) X(CmdCopyImageToBuffer) X(CmdCopyBuffer) X(CmdFillBuffer) X(CreateRenderPass) X(CreateFramebuffer) X(QueueSubmit) X(CreateFence) \
  X(WaitForFences) X(ResetFences) X(DeviceWaitIdle) X(DestroyDevice) X(DestroyInstance) X(FreeMemory) X(DestroyBuffer) X(GetDeviceProcAddr)
#define DECLARE(f) static PFN_vk##f f;
FUNCS(DECLARE)
static PFN_vkGetInstanceProcAddr get;
static VkDevice dev;
static VkPhysicalDevice gpu;
static VkPhysicalDeviceMemoryProperties mem;

#define OK(x) do { VkResult r_ = (x); if (r_ != VK_SUCCESS) { printf("FAIL %s:%d: %d\n", #x, __LINE__, r_); exit(1); } } while (0)

static double now(void) {
  struct timespec t;
  clock_gettime(CLOCK_MONOTONIC, &t);
  return t.tv_sec + t.tv_nsec / 1e9;
}

static uint64_t fnv(const void *p, size_t n) {
  uint64_t h = 0xcbf29ce484222325;
  for (size_t i = 0; i < n; i++) h = (h ^ ((const uint8_t *)p)[i]) * 0x100000001b3;
  return h;
}

static uint32_t kind(uint32_t bits, VkMemoryPropertyFlags want) {
  for (uint32_t i = 0; i < mem.memoryTypeCount; i++)
    if (bits >> i & 1 && (mem.memoryTypes[i].propertyFlags & want) == want) return i;
  printf("FAIL no memory type %x\n", want);
  exit(1);
}

static VkDeviceMemory take(VkMemoryRequirements r, VkMemoryPropertyFlags want) {
  VkMemoryAllocateInfo a = {VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO, .allocationSize = r.size, .memoryTypeIndex = kind(r.memoryTypeBits, want)};
  VkDeviceMemory m;
  OK(AllocateMemory(dev, &a, 0, &m));
  return m;
}

static VkBuffer buffer(VkDeviceSize size, VkBufferUsageFlags use, VkMemoryPropertyFlags want, void **map) {
  VkBufferCreateInfo c = {VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO, .size = size, .usage = use};
  VkBuffer b;
  VkMemoryRequirements r;
  OK(CreateBuffer(dev, &c, 0, &b));
  GetBufferMemoryRequirements(dev, b, &r);
  VkDeviceMemory m = take(r, want);
  OK(BindBufferMemory(dev, b, m, 0));
  if (map) OK(MapMemory(dev, m, 0, VK_WHOLE_SIZE, 0, map));
  return b;
}

static VkImage image(uint32_t w, uint32_t h, VkFormat f, VkImageUsageFlags use, VkImageAspectFlags aspect, VkImageView *view) {
  VkImageCreateInfo c = {VK_STRUCTURE_TYPE_IMAGE_CREATE_INFO, .imageType = VK_IMAGE_TYPE_2D, .format = f, .extent = {w, h, 1}, .mipLevels = 1, .arrayLayers = 1, .samples = 1, .usage = use};
  VkImage i;
  VkMemoryRequirements r;
  OK(CreateImage(dev, &c, 0, &i));
  GetImageMemoryRequirements(dev, i, &r);
  OK(BindImageMemory(dev, i, take(r, VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT), 0));
  VkImageViewCreateInfo v = {VK_STRUCTURE_TYPE_IMAGE_VIEW_CREATE_INFO, .image = i, .viewType = VK_IMAGE_VIEW_TYPE_2D, .format = f, .subresourceRange = {aspect, 0, 1, 0, 1}};
  OK(CreateImageView(dev, &v, 0, view));
  return i;
}

static VkShaderModule shader(const uint32_t *code, size_t size) {
  VkShaderModuleCreateInfo c = {VK_STRUCTURE_TYPE_SHADER_MODULE_CREATE_INFO, .codeSize = size, .pCode = code};
  VkShaderModule m;
  OK(CreateShaderModule(dev, &c, 0, &m));
  return m;
}

static void barrier(VkCommandBuffer cb, VkImage i, VkImageLayout from, VkImageLayout to, VkAccessFlags src, VkAccessFlags dst, VkPipelineStageFlags a, VkPipelineStageFlags b) {
  VkImageMemoryBarrier m = {VK_STRUCTURE_TYPE_IMAGE_MEMORY_BARRIER, 0, src, dst, from, to, VK_QUEUE_FAMILY_IGNORED, VK_QUEUE_FAMILY_IGNORED, i, {VK_IMAGE_ASPECT_COLOR_BIT, 0, 1, 0, 1}};
  CmdPipelineBarrier(cb, a, b, 0, 0, 0, 0, 0, 1, &m);
}

// CPU のふつうのメモリを GPU に見せて (VK_EXT_external_memory_host)、そこに写させる
static void import(VkQueue q, VkCommandBuffer cb, VkFence fence, VkBuffer from, size_t size, size_t align) {
  PFN_vkGetMemoryHostPointerPropertiesEXT props = (void *)GetDeviceProcAddr(dev, "vkGetMemoryHostPointerPropertiesEXT");
  if (!props || size % align) {
    printf("host memory: skipped\n");
    return;
  }
  const VkExternalMemoryHandleTypeFlagBits type = VK_EXTERNAL_MEMORY_HANDLE_TYPE_HOST_ALLOCATION_BIT_EXT;
  uint8_t *p = mmap(0, size, PROT_READ | PROT_WRITE, MAP_PRIVATE | MAP_ANONYMOUS, -1, 0);
  VkMemoryHostPointerPropertiesEXT h = {VK_STRUCTURE_TYPE_MEMORY_HOST_POINTER_PROPERTIES_EXT};
  OK(props(dev, type, p, &h));
  VkExternalMemoryBufferCreateInfo e = {VK_STRUCTURE_TYPE_EXTERNAL_MEMORY_BUFFER_CREATE_INFO, .handleTypes = type};
  VkBufferCreateInfo c = {VK_STRUCTURE_TYPE_BUFFER_CREATE_INFO, &e, .size = size, .usage = VK_BUFFER_USAGE_TRANSFER_DST_BIT};
  VkBuffer b;
  VkMemoryRequirements r;
  OK(CreateBuffer(dev, &c, 0, &b));
  GetBufferMemoryRequirements(dev, b, &r);
  VkImportMemoryHostPointerInfoEXT i = {VK_STRUCTURE_TYPE_IMPORT_MEMORY_HOST_POINTER_INFO_EXT, 0, type, p};
  VkMemoryAllocateInfo a = {VK_STRUCTURE_TYPE_MEMORY_ALLOCATE_INFO, &i, size, kind(h.memoryTypeBits & r.memoryTypeBits, 0)};
  VkDeviceMemory m;
  OK(AllocateMemory(dev, &a, 0, &m));
  OK(BindBufferMemory(dev, b, m, 0));
  VkCommandBufferBeginInfo begin = {VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO};
  OK(BeginCommandBuffer(cb, &begin));
  CmdCopyBuffer(cb, from, b, 1, &(VkBufferCopy){0, 0, size});
  OK(EndCommandBuffer(cb));
  VkSubmitInfo s = {VK_STRUCTURE_TYPE_SUBMIT_INFO, .commandBufferCount = 1, .pCommandBuffers = &cb};
  OK(QueueSubmit(q, 1, &s, fence));
  OK(WaitForFences(dev, 1, &fence, 1, 10000000000));
  OK(ResetFences(dev, 1, &fence));
  printf("host memory: %016llx\n", (unsigned long long)fnv(p, size));
  DestroyBuffer(dev, b, 0);
  FreeMemory(dev, m, 0);
  munmap(p, size);
}

int main(int argc, char **argv) {
  uint32_t frames = argc > 1 ? atoi(argv[1]) : 300;
  const char *libs[] = {"libvulkan.so.1", "libvulkan.dylib", "/opt/homebrew/lib/libvulkan.dylib"};
  void *lib = 0;
  for (int i = 0; i < 3 && !lib; i++) lib = dlopen(libs[i], RTLD_NOW);
  if (!lib || !(get = (void *)dlsym(lib, "vkGetInstanceProcAddr"))) {
    printf("FAIL %s\n", dlerror());
    return 1;
  }
  double t0 = now();
  int mac = 0;
#ifdef __APPLE__
  mac = 1;
#endif
  VkApplicationInfo app = {VK_STRUCTURE_TYPE_APPLICATION_INFO, .apiVersion = VK_API_VERSION_1_1};
  const char *portable = "VK_KHR_portability_enumeration";
  VkInstanceCreateInfo ic = {VK_STRUCTURE_TYPE_INSTANCE_CREATE_INFO, .flags = mac ? 1 : 0, .pApplicationInfo = &app, .enabledExtensionCount = mac, .ppEnabledExtensionNames = &portable};
  VkInstance inst;
  OK(((PFN_vkCreateInstance)get(0, "vkCreateInstance"))(&ic, 0, &inst));
#define LOAD(f) if (!(f = (PFN_vk##f)get(inst, "vk" #f))) { printf("FAIL no vk" #f "\n"); return 1; }
  FUNCS(LOAD)
  uint32_t n = 1;
  EnumeratePhysicalDevices(inst, &n, &gpu);
  if (!n) {
    printf("FAIL no GPU\n");
    return 1;
  }
  VkPhysicalDeviceExternalMemoryHostPropertiesEXT host = {VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_EXTERNAL_MEMORY_HOST_PROPERTIES_EXT};
  VkPhysicalDeviceProperties2 pr = {VK_STRUCTURE_TYPE_PHYSICAL_DEVICE_PROPERTIES_2, &host};
  GetPhysicalDeviceProperties2(gpu, &pr);
  GetPhysicalDeviceMemoryProperties(gpu, &mem);
  printf("%s, driver %x\n", pr.properties.deviceName, pr.properties.driverVersion);
  VkExtensionProperties ext[400];
  n = 400;
  EnumerateDeviceExtensionProperties(gpu, 0, &n, ext);
  const char *use[2];
  uint32_t nuse = 0;
  for (uint32_t i = 0; i < n; i++) {
    if (!strcmp(ext[i].extensionName, "VK_EXT_external_memory_host")) use[nuse++] = "VK_EXT_external_memory_host";
    if (!strcmp(ext[i].extensionName, "VK_KHR_portability_subset")) use[nuse++] = "VK_KHR_portability_subset";
  }
  // 1 つめの列の種類: 絵も計算もできるもの
  float one = 1;
  VkDeviceQueueCreateInfo qc = {VK_STRUCTURE_TYPE_DEVICE_QUEUE_CREATE_INFO, .queueCount = 1, .pQueuePriorities = &one};
  VkDeviceCreateInfo dc = {VK_STRUCTURE_TYPE_DEVICE_CREATE_INFO, .queueCreateInfoCount = 1, .pQueueCreateInfos = &qc, .enabledExtensionCount = nuse, .ppEnabledExtensionNames = use};
  OK(CreateDevice(gpu, &dc, 0, &dev));
  VkQueue q;
  GetDeviceQueue(dev, 0, 0, &q);

  // 置くもの
  const VkMemoryPropertyFlags near = VK_MEMORY_PROPERTY_DEVICE_LOCAL_BIT, shared = VK_MEMORY_PROPERTY_HOST_VISIBLE_BIT | VK_MEMORY_PROPERTY_HOST_COHERENT_BIT;
  VkImageView texv, colorv, depthv;
  VkImage tex = image(T, T, VK_FORMAT_R8G8B8A8_UNORM, VK_IMAGE_USAGE_STORAGE_BIT | VK_IMAGE_USAGE_SAMPLED_BIT, VK_IMAGE_ASPECT_COLOR_BIT, &texv);
  VkImage color = image(W, H, VK_FORMAT_R8G8B8A8_UNORM, VK_IMAGE_USAGE_COLOR_ATTACHMENT_BIT | VK_IMAGE_USAGE_TRANSFER_SRC_BIT, VK_IMAGE_ASPECT_COLOR_BIT, &colorv);
  image(W, H, VK_FORMAT_D32_SFLOAT, VK_IMAGE_USAGE_DEPTH_STENCIL_ATTACHMENT_BIT, VK_IMAGE_ASPECT_DEPTH_BIT, &depthv);
  VkBuffer numbers = buffer(NUMBERS, VK_BUFFER_USAGE_STORAGE_BUFFER_BIT | VK_BUFFER_USAGE_TRANSFER_SRC_BIT | VK_BUFFER_USAGE_TRANSFER_DST_BIT, near, 0);
  void *seen;
  VkBuffer back = buffer(IMAGE + NUMBERS, VK_BUFFER_USAGE_TRANSFER_DST_BIT | VK_BUFFER_USAGE_TRANSFER_SRC_BIT, shared, &seen);
  VkSamplerCreateInfo sc = {VK_STRUCTURE_TYPE_SAMPLER_CREATE_INFO, .magFilter = VK_FILTER_LINEAR, .minFilter = VK_FILTER_LINEAR};
  VkSampler sampler;
  OK(CreateSampler(dev, &sc, 0, &sampler));

  const VkShaderStageFlags all = VK_SHADER_STAGE_COMPUTE_BIT | VK_SHADER_STAGE_VERTEX_BIT | VK_SHADER_STAGE_FRAGMENT_BIT;
  VkDescriptorSetLayoutBinding binds[] = {{0, VK_DESCRIPTOR_TYPE_STORAGE_IMAGE, 1, all}, {1, VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER, 1, all}, {2, VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, 1, VK_SHADER_STAGE_COMPUTE_BIT}};
  VkDescriptorSetLayoutCreateInfo lc = {VK_STRUCTURE_TYPE_DESCRIPTOR_SET_LAYOUT_CREATE_INFO, .bindingCount = 3, .pBindings = binds};
  VkDescriptorSetLayout setl;
  OK(CreateDescriptorSetLayout(dev, &lc, 0, &setl));
  VkPushConstantRange push = {all, 0, 8};
  VkPipelineLayoutCreateInfo plc = {VK_STRUCTURE_TYPE_PIPELINE_LAYOUT_CREATE_INFO, .setLayoutCount = 1, .pSetLayouts = &setl, .pushConstantRangeCount = 1, .pPushConstantRanges = &push};
  VkPipelineLayout layout;
  OK(CreatePipelineLayout(dev, &plc, 0, &layout));
  VkDescriptorPoolSize sizes[] = {{VK_DESCRIPTOR_TYPE_STORAGE_IMAGE, 1}, {VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER, 1}, {VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, 1}};
  VkDescriptorPoolCreateInfo dpc = {VK_STRUCTURE_TYPE_DESCRIPTOR_POOL_CREATE_INFO, .maxSets = 1, .poolSizeCount = 3, .pPoolSizes = sizes};
  VkDescriptorPool pool;
  OK(CreateDescriptorPool(dev, &dpc, 0, &pool));
  VkDescriptorSetAllocateInfo dsa = {VK_STRUCTURE_TYPE_DESCRIPTOR_SET_ALLOCATE_INFO, 0, pool, 1, &setl};
  VkDescriptorSet set;
  OK(AllocateDescriptorSets(dev, &dsa, &set));
  VkDescriptorImageInfo di = {sampler, texv, VK_IMAGE_LAYOUT_GENERAL};
  VkDescriptorBufferInfo db = {numbers, 0, VK_WHOLE_SIZE};
  VkWriteDescriptorSet w[3] = {
      {VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET, 0, set, 0, 0, 1, VK_DESCRIPTOR_TYPE_STORAGE_IMAGE, &di},
      {VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET, 0, set, 1, 0, 1, VK_DESCRIPTOR_TYPE_COMBINED_IMAGE_SAMPLER, &di},
      {VK_STRUCTURE_TYPE_WRITE_DESCRIPTOR_SET, 0, set, 2, 0, 1, VK_DESCRIPTOR_TYPE_STORAGE_BUFFER, 0, &db},
  };
  UpdateDescriptorSets(dev, 3, w, 0, 0);

  // 描きかた
  VkAttachmentDescription at[] = {
      {0, VK_FORMAT_R8G8B8A8_UNORM, 1, VK_ATTACHMENT_LOAD_OP_CLEAR, VK_ATTACHMENT_STORE_OP_STORE, 2, 1, VK_IMAGE_LAYOUT_UNDEFINED, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL},
      {0, VK_FORMAT_D32_SFLOAT, 1, VK_ATTACHMENT_LOAD_OP_CLEAR, VK_ATTACHMENT_STORE_OP_DONT_CARE, 2, 1, VK_IMAGE_LAYOUT_UNDEFINED, VK_IMAGE_LAYOUT_DEPTH_STENCIL_ATTACHMENT_OPTIMAL},
  };
  VkAttachmentReference cr = {0, VK_IMAGE_LAYOUT_COLOR_ATTACHMENT_OPTIMAL}, dr = {1, VK_IMAGE_LAYOUT_DEPTH_STENCIL_ATTACHMENT_OPTIMAL};
  VkSubpassDescription sub = {.colorAttachmentCount = 1, .pColorAttachments = &cr, .pDepthStencilAttachment = &dr};
  const VkPipelineStageFlags tests = VK_PIPELINE_STAGE_EARLY_FRAGMENT_TESTS_BIT | VK_PIPELINE_STAGE_LATE_FRAGMENT_TESTS_BIT | VK_PIPELINE_STAGE_COLOR_ATTACHMENT_OUTPUT_BIT;
  const VkAccessFlags wr = VK_ACCESS_COLOR_ATTACHMENT_WRITE_BIT | VK_ACCESS_DEPTH_STENCIL_ATTACHMENT_WRITE_BIT | VK_ACCESS_DEPTH_STENCIL_ATTACHMENT_READ_BIT;
  VkSubpassDependency deps[] = {{VK_SUBPASS_EXTERNAL, 0, tests | VK_PIPELINE_STAGE_TRANSFER_BIT, tests, wr, wr}, {0, VK_SUBPASS_EXTERNAL, tests, VK_PIPELINE_STAGE_TRANSFER_BIT, wr, VK_ACCESS_TRANSFER_READ_BIT}};
  VkRenderPassCreateInfo rc = {VK_STRUCTURE_TYPE_RENDER_PASS_CREATE_INFO, .attachmentCount = 2, .pAttachments = at, .subpassCount = 1, .pSubpasses = &sub, .dependencyCount = 2, .pDependencies = deps};
  VkRenderPass pass;
  OK(CreateRenderPass(dev, &rc, 0, &pass));
  VkImageView views[] = {colorv, depthv};
  VkFramebufferCreateInfo fc = {VK_STRUCTURE_TYPE_FRAMEBUFFER_CREATE_INFO, .renderPass = pass, .attachmentCount = 2, .pAttachments = views, .width = W, .height = H, .layers = 1};
  VkFramebuffer fb;
  OK(CreateFramebuffer(dev, &fc, 0, &fb));
#define STAGE(s, code) {VK_STRUCTURE_TYPE_PIPELINE_SHADER_STAGE_CREATE_INFO, .stage = s, .module = shader(code, sizeof code), .pName = "main"}
  VkComputePipelineCreateInfo cc = {VK_STRUCTURE_TYPE_COMPUTE_PIPELINE_CREATE_INFO, .stage = STAGE(VK_SHADER_STAGE_COMPUTE_BIT, fill_comp), .layout = layout};
  VkPipeline fill, tri;
  OK(CreateComputePipelines(dev, 0, 1, &cc, 0, &fill));
  VkPipelineShaderStageCreateInfo stages[] = {STAGE(VK_SHADER_STAGE_VERTEX_BIT, tri_vert), STAGE(VK_SHADER_STAGE_FRAGMENT_BIT, tri_frag)};
  VkPipelineVertexInputStateCreateInfo vi = {VK_STRUCTURE_TYPE_PIPELINE_VERTEX_INPUT_STATE_CREATE_INFO};
  VkPipelineInputAssemblyStateCreateInfo ia = {VK_STRUCTURE_TYPE_PIPELINE_INPUT_ASSEMBLY_STATE_CREATE_INFO, .topology = VK_PRIMITIVE_TOPOLOGY_TRIANGLE_LIST};
  VkViewport vp = {0, 0, W, H, 0, 1};
  VkRect2D area = {{0, 0}, {W, H}};
  VkPipelineViewportStateCreateInfo vs = {VK_STRUCTURE_TYPE_PIPELINE_VIEWPORT_STATE_CREATE_INFO, .viewportCount = 1, .pViewports = &vp, .scissorCount = 1, .pScissors = &area};
  VkPipelineRasterizationStateCreateInfo rs = {VK_STRUCTURE_TYPE_PIPELINE_RASTERIZATION_STATE_CREATE_INFO, .lineWidth = 1};
  VkPipelineMultisampleStateCreateInfo ms = {VK_STRUCTURE_TYPE_PIPELINE_MULTISAMPLE_STATE_CREATE_INFO, .rasterizationSamples = 1};
  VkPipelineDepthStencilStateCreateInfo ds = {VK_STRUCTURE_TYPE_PIPELINE_DEPTH_STENCIL_STATE_CREATE_INFO, .depthTestEnable = 1, .depthWriteEnable = 1, .depthCompareOp = VK_COMPARE_OP_LESS};
  VkPipelineColorBlendAttachmentState ba = {.colorWriteMask = 15};
  VkPipelineColorBlendStateCreateInfo bs = {VK_STRUCTURE_TYPE_PIPELINE_COLOR_BLEND_STATE_CREATE_INFO, .attachmentCount = 1, .pAttachments = &ba};
  VkGraphicsPipelineCreateInfo gc = {VK_STRUCTURE_TYPE_GRAPHICS_PIPELINE_CREATE_INFO, 0, 0, 2, stages, &vi, &ia, 0, &vs, &rs, &ms, &ds, &bs, 0, layout, pass};
  OK(CreateGraphicsPipelines(dev, 0, 1, &gc, 0, &tri));

  // AHEAD コマまで先に頼む
  VkCommandPoolCreateInfo cpc = {VK_STRUCTURE_TYPE_COMMAND_POOL_CREATE_INFO, .flags = VK_COMMAND_POOL_CREATE_RESET_COMMAND_BUFFER_BIT};
  VkCommandPool cp;
  OK(CreateCommandPool(dev, &cpc, 0, &cp));
  VkCommandBufferAllocateInfo ca = {VK_STRUCTURE_TYPE_COMMAND_BUFFER_ALLOCATE_INFO, .commandPool = cp, .commandBufferCount = AHEAD};
  VkCommandBuffer cbs[AHEAD];
  VkFence fences[AHEAD];
  OK(AllocateCommandBuffers(dev, &ca, cbs));
  for (int i = 0; i < AHEAD; i++) {
    VkFenceCreateInfo f = {VK_STRUCTURE_TYPE_FENCE_CREATE_INFO, .flags = VK_FENCE_CREATE_SIGNALED_BIT};
    OK(CreateFence(dev, &f, 0, &fences[i]));
  }
  double t1 = now(), slow = 0, last = t1;
  for (uint32_t k = 0; k < frames; k++) {
    VkCommandBuffer cb = cbs[k % AHEAD];
    OK(WaitForFences(dev, 1, &fences[k % AHEAD], 1, 10000000000));
    OK(ResetFences(dev, 1, &fences[k % AHEAD]));
    double t = now();
    if (k > AHEAD && t - last > slow) slow = t - last;
    last = t;
    VkCommandBufferBeginInfo begin = {VK_STRUCTURE_TYPE_COMMAND_BUFFER_BEGIN_INFO};
    uint32_t pc[2] = {k, TRIANGLES};
    OK(BeginCommandBuffer(cb, &begin));
    VkMemoryBarrier mb = {VK_STRUCTURE_TYPE_MEMORY_BARRIER, 0, VK_ACCESS_MEMORY_WRITE_BIT, VK_ACCESS_MEMORY_READ_BIT | VK_ACCESS_MEMORY_WRITE_BIT};
    CmdPipelineBarrier(cb, VK_PIPELINE_STAGE_ALL_COMMANDS_BIT, VK_PIPELINE_STAGE_ALL_COMMANDS_BIT, 0, 1, &mb, 0, 0, 0, 0);
    if (k == 0) {
      CmdFillBuffer(cb, numbers, 0, VK_WHOLE_SIZE, 1);
      CmdPipelineBarrier(cb, VK_PIPELINE_STAGE_ALL_COMMANDS_BIT, VK_PIPELINE_STAGE_ALL_COMMANDS_BIT, 0, 1, &mb, 0, 0, 0, 0);
    }
    CmdPushConstants(cb, layout, all, 0, 8, pc);
    barrier(cb, tex, VK_IMAGE_LAYOUT_UNDEFINED, VK_IMAGE_LAYOUT_GENERAL, 0, VK_ACCESS_SHADER_WRITE_BIT, VK_PIPELINE_STAGE_FRAGMENT_SHADER_BIT, VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT);
    CmdBindPipeline(cb, VK_PIPELINE_BIND_POINT_COMPUTE, fill);
    CmdBindDescriptorSets(cb, VK_PIPELINE_BIND_POINT_COMPUTE, layout, 0, 1, &set, 0, 0);
    CmdDispatch(cb, T / 8, T / 8, 1);
    barrier(cb, tex, VK_IMAGE_LAYOUT_GENERAL, VK_IMAGE_LAYOUT_GENERAL, VK_ACCESS_SHADER_WRITE_BIT, VK_ACCESS_SHADER_READ_BIT, VK_PIPELINE_STAGE_COMPUTE_SHADER_BIT, VK_PIPELINE_STAGE_FRAGMENT_SHADER_BIT);
    VkClearValue clear[2] = {{.color = {.float32 = {0.1f, 0.1f, 0.2f, 1}}}, {.depthStencil = {1, 0}}};
    VkRenderPassBeginInfo rb = {VK_STRUCTURE_TYPE_RENDER_PASS_BEGIN_INFO, 0, pass, fb, area, 2, clear};
    CmdBeginRenderPass(cb, &rb, VK_SUBPASS_CONTENTS_INLINE);
    CmdBindPipeline(cb, VK_PIPELINE_BIND_POINT_GRAPHICS, tri);
    CmdBindDescriptorSets(cb, VK_PIPELINE_BIND_POINT_GRAPHICS, layout, 0, 1, &set, 0, 0);
    CmdDraw(cb, 3, TRIANGLES, 0, 0);
    CmdEndRenderPass(cb);
    CmdCopyImageToBuffer(cb, color, VK_IMAGE_LAYOUT_TRANSFER_SRC_OPTIMAL, back, 1, &(VkBufferImageCopy){0, 0, 0, {VK_IMAGE_ASPECT_COLOR_BIT, 0, 0, 1}, {0, 0, 0}, {W, H, 1}});
    CmdPipelineBarrier(cb, VK_PIPELINE_STAGE_ALL_COMMANDS_BIT, VK_PIPELINE_STAGE_ALL_COMMANDS_BIT, 0, 1, &mb, 0, 0, 0, 0);
    CmdCopyBuffer(cb, numbers, back, 1, &(VkBufferCopy){0, IMAGE, NUMBERS});
    mb.dstAccessMask = VK_ACCESS_HOST_READ_BIT;
    CmdPipelineBarrier(cb, VK_PIPELINE_STAGE_TRANSFER_BIT, VK_PIPELINE_STAGE_HOST_BIT, 0, 1, &mb, 0, 0, 0, 0);
    OK(EndCommandBuffer(cb));
    VkSubmitInfo s = {VK_STRUCTURE_TYPE_SUBMIT_INFO, .commandBufferCount = 1, .pCommandBuffers = &cb};
    OK(QueueSubmit(q, 1, &s, fences[k % AHEAD]));
  }
  OK(DeviceWaitIdle(dev));
  double t2 = now();
  uint8_t *copy = malloc(IMAGE + NUMBERS);
  memcpy(copy, seen, IMAGE + NUMBERS);
  double t3 = now();
  printf("image: %016llx\nnumbers: %016llx\n", (unsigned long long)fnv(copy, IMAGE), (unsigned long long)fnv(copy + IMAGE, NUMBERS));
  OK(ResetFences(dev, 1, &fences[0]));
  import(q, cbs[0], fences[0], back, IMAGE / 65536 * 65536, host.minImportedHostPointerAlignment ? host.minImportedHostPointerAlignment : 1 << 30);
  printf("time: start %.0f ms, %u frames %.0f fps, slowest %.2f ms, read %.0f MB/s\n", (t1 - t0) * 1e3, frames, frames / (t2 - t1), slow * 1e3, (IMAGE + NUMBERS) / (t3 - t2) / 1e6);
  if (argc > 2) {
    FILE *f = fopen(argv[2], "wb");
    fprintf(f, "P6 %d %d 255\n", W, H);
    for (int i = 0; i < W * H; i++) fwrite(copy + i * 4, 1, 3, f);
    fclose(f);
  }
  DestroyDevice(dev, 0);
  DestroyInstance(inst, 0);
  printf("draw: ok\n");
  return 0;
}
