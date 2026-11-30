mod fake_device;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::ffi::c_void;
use std::ptr;

use fake_device::{
    DEVICE_LOCAL, Dedicated, FakeDevice, HOST_COHERENT, MapFault, ResourceKind, ResourceSetup,
};
use proptest::prelude::*;
use proptest::sample::Index;
use proptest::strategy::ValueTree;
use proptest::test_runner::{RngAlgorithm, TestRng, TestRunner};
use vulkan::vk;
use vulkan_alloc::{
    Allocation, AllocationCreateDesc, AllocationError, AllocationResourceClass, Allocator,
    AllocatorCreateDesc, FreeError, MemoryLocation, ResourceAllocationDesc,
};

const LONGEST_SEQUENCE: usize = 12;
const COVERAGE_SEQUENCES: usize = 6000;
const LEAST_COUNT_OF_AN_EVENT: usize = 10;

macro_rules! ensure {
    ($condition:expr, $($message:tt)*) => {
        if !$condition {
            return Err(TestCaseError::fail(format!($($message)*)));
        }
    };
}

#[repr(C)]
struct ExternalFormat {
    s_type: vk::StructureType,
    p_next: *mut c_void,
    external_format: u64,
}

enum Node {
    Usage2(vk::BufferUsageFlags2CreateInfo<'static>),
    ExternalBuffer(vk::ExternalMemoryBufferCreateInfo<'static>),
    DedicatedBufferNv(vk::DedicatedAllocationBufferCreateInfoNV<'static>),
    Flags2(vk::ImageCreateFlags2CreateInfoKHR<'static>),
    ExternalImage(vk::ExternalMemoryImageCreateInfo<'static>),
    ExternalImageNv(vk::ExternalMemoryImageCreateInfoNV<'static>),
    DedicatedImageNv(vk::DedicatedAllocationImageCreateInfoNV<'static>),
    Swapchain(vk::ImageSwapchainCreateInfoKHR<'static>),
    ExternalFormat(ExternalFormat),
    Tagged(vk::BaseInStructure<'static>),
}

impl Node {
    fn base(&mut self) -> *mut vk::BaseOutStructure<'static> {
        match self {
            Node::Usage2(s) => ptr::from_mut(s).cast(),
            Node::ExternalBuffer(s) => ptr::from_mut(s).cast(),
            Node::DedicatedBufferNv(s) => ptr::from_mut(s).cast(),
            Node::Flags2(s) => ptr::from_mut(s).cast(),
            Node::ExternalImage(s) => ptr::from_mut(s).cast(),
            Node::ExternalImageNv(s) => ptr::from_mut(s).cast(),
            Node::DedicatedImageNv(s) => ptr::from_mut(s).cast(),
            Node::Swapchain(s) => ptr::from_mut(s).cast(),
            Node::ExternalFormat(s) => ptr::from_mut(s).cast(),
            Node::Tagged(s) => ptr::from_mut(s).cast(),
        }
    }
}

struct Chain(Vec<Node>);

impl Chain {
    fn link(&mut self) -> *const c_void {
        let mut head: *mut vk::BaseOutStructure<'static> = ptr::null_mut();
        for node in self.0.iter_mut().rev() {
            let base = node.base();
            unsafe { (*base).p_next = head };
            head = base;
        }
        head.cast_const().cast()
    }
}

fn tagged(s_type: vk::StructureType) -> Node {
    Node::Tagged(vk::BaseInStructure {
        s_type,
        p_next: ptr::null(),
        _marker: std::marker::PhantomData,
    })
}

#[derive(Debug, Clone)]
struct BufferMake {
    flags: vk::BufferCreateFlags,
    usage: vk::BufferUsageFlags,
    usage2: Option<vk::BufferUsageFlags2>,
    external: Option<vk::ExternalMemoryHandleTypeFlags>,
    dedicated_nv: Option<bool>,
    buffer_collection: bool,
}

#[derive(Debug, Clone)]
struct ImageMake {
    flags: vk::ImageCreateFlags,
    flags2: Option<vk::ImageCreateFlags2KHR>,
    tiling: vk::ImageTiling,
    external: Option<vk::ExternalMemoryHandleTypeFlags>,
    external_nv: Option<bool>,
    dedicated_nv: Option<bool>,
    swapchain: Option<bool>,
    external_format: Option<(vk::StructureType, u64)>,
    imported_from: Option<vk::StructureType>,
}

#[derive(Debug, Clone)]
enum Make {
    Buffer(BufferMake),
    Image(ImageMake),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Fault {
    None,
    Creation(vk::VkResult),
    ModifierQuery(vk::VkResult),
    Allocation(vk::VkResult),
    Map(vk::VkResult),
    NullMapping,
    Bind(vk::VkResult),
}

#[derive(Debug, Clone)]
struct Create {
    make: Make,
    buffer_size: u64,
    setup: ResourceSetup,
    location: MemoryLocation,
    memory_type_bits: u32,
    mapped: Option<bool>,
    memory_allocate_flags: vk::MemoryAllocateFlags,
    alignment: u64,
    named: bool,
    fault: Fault,
}

#[derive(Debug, Clone)]
enum Op {
    Create(Create),
    Destroy { target: Index, mapping_held: bool },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Refusal {
    SparseBuffer,
    SparseImage,
    DisjointImage,
    DeviceAddressCaptureReplay,
    DescriptorBufferCaptureReplay,
    ImageCaptureReplay,
    DedicatedBufferNv,
    DedicatedImageNv,
    ExternalImageNv,
    BufferCollectionBuffer,
    BufferCollectionImage,
    AndroidHardwareBuffer,
    ScreenBuffer,
    Swapchain,
    ExternalFormatAndroid,
    ExternalFormatQnx,
    ExternalFormatOhos,
    MetalTexture,
    MetalIoSurface,
    Alignment,
    DeviceMaskInTheDescription,
    DeviceMaskOfTheAllocator,
}

impl Refusal {
    const ALL: [Refusal; 22] = [
        Refusal::SparseBuffer,
        Refusal::SparseImage,
        Refusal::DisjointImage,
        Refusal::DeviceAddressCaptureReplay,
        Refusal::DescriptorBufferCaptureReplay,
        Refusal::ImageCaptureReplay,
        Refusal::DedicatedBufferNv,
        Refusal::DedicatedImageNv,
        Refusal::ExternalImageNv,
        Refusal::BufferCollectionBuffer,
        Refusal::BufferCollectionImage,
        Refusal::AndroidHardwareBuffer,
        Refusal::ScreenBuffer,
        Refusal::Swapchain,
        Refusal::ExternalFormatAndroid,
        Refusal::ExternalFormatQnx,
        Refusal::ExternalFormatOhos,
        Refusal::MetalTexture,
        Refusal::MetalIoSurface,
        Refusal::Alignment,
        Refusal::DeviceMaskInTheDescription,
        Refusal::DeviceMaskOfTheAllocator,
    ];
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Stage {
    Creation,
    ModifierQuery,
    OwnMemoryAllocation,
    SharedBlockAllocation,
    OwnMemoryMap,
    SharedBlockMap,
    NullMapping,
    Bind,
}

impl Stage {
    const ALL: [Stage; 8] = [
        Stage::Creation,
        Stage::ModifierQuery,
        Stage::OwnMemoryAllocation,
        Stage::SharedBlockAllocation,
        Stage::OwnMemoryMap,
        Stage::SharedBlockMap,
        Stage::NullMapping,
        Stage::Bind,
    ];
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Event {
    Created,
    CreatedImage,
    SharedWithAnother,
    Destroyed,
    DestroyRefusedForAMapping,
    RefusedOnlyFor(Refusal),
    AcceptedDedicatedNvFalse,
    AcceptedEmptyExternalNv,
    AcceptedNullSwapchain,
    AcceptedExternalFormatZero,
    AcceptedFlags2WithoutTheRefusedFlags,
    DeviceAddressAdded,
    DeviceAddressAddedByUsage2,
    DeviceAddressRemovedByUsage2,
    FailedAt(Stage),
    NoCompatibleMemoryType,
    DedicatedPreferredOnly,
    DedicatedRequired,
    DedicatedForExport,
    AlignmentRaisedInASharedBlock,
    NonLinearDrmImage,
    LinearDrmImage,
    MemoryTypeChangedByTheMask,
    MappedByDefault,
    CustomLocationMappedByDefault,
    HostVisibleMemoryUnmappedByDefault,
    EmptyBlockReplacedOnFailure,
}

fn every_event() -> Vec<Event> {
    let mut events = vec![
        Event::Created,
        Event::CreatedImage,
        Event::SharedWithAnother,
        Event::Destroyed,
        Event::DestroyRefusedForAMapping,
        Event::AcceptedDedicatedNvFalse,
        Event::AcceptedEmptyExternalNv,
        Event::AcceptedNullSwapchain,
        Event::AcceptedExternalFormatZero,
        Event::AcceptedFlags2WithoutTheRefusedFlags,
        Event::DeviceAddressAdded,
        Event::DeviceAddressAddedByUsage2,
        Event::DeviceAddressRemovedByUsage2,
        Event::NoCompatibleMemoryType,
        Event::DedicatedPreferredOnly,
        Event::DedicatedRequired,
        Event::DedicatedForExport,
        Event::AlignmentRaisedInASharedBlock,
        Event::NonLinearDrmImage,
        Event::LinearDrmImage,
        Event::MemoryTypeChangedByTheMask,
        Event::MappedByDefault,
        Event::CustomLocationMappedByDefault,
        Event::HostVisibleMemoryUnmappedByDefault,
        Event::EmptyBlockReplacedOnFailure,
    ];
    events.extend(Refusal::ALL.map(Event::RefusedOnlyFor));
    events.extend(Stage::ALL.map(Event::FailedAt));
    events
}

type Outcomes = BTreeMap<Event, usize>;

fn flags_of<T: Copy + std::fmt::Debug + std::ops::BitOr<Output = T> + 'static>(
    empty: T,
    choices: Vec<T>,
) -> impl Strategy<Value = T> {
    prop_oneof![
        14 => Just(empty),
        2 => prop::sample::select(choices.clone()),
        1 => prop::sample::subsequence(choices.clone(), 0..=choices.len()).prop_map(move |chosen| {
            chosen.into_iter().fold(empty, |flags, flag| flags | flag)
        }),
    ]
}

fn handle_types() -> impl Strategy<Value = vk::ExternalMemoryHandleTypeFlags> {
    prop::sample::select(vec![
        vk::ExternalMemoryHandleTypeFlags::empty(),
        vk::ExternalMemoryHandleTypeFlags::OPAQUE_FD,
        vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT,
        vk::ExternalMemoryHandleTypeFlags::OPAQUE_FD
            | vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT,
    ])
}

fn sometimes<T: std::fmt::Debug + Clone>(
    value: impl Strategy<Value = T>,
) -> impl Strategy<Value = Option<T>> {
    prop::option::weighted(0.06, value)
}

fn buffer_make() -> impl Strategy<Value = BufferMake> {
    (
        flags_of(
            vk::BufferCreateFlags::empty(),
            vec![
                vk::BufferCreateFlags::SPARSE_BINDING,
                vk::BufferCreateFlags::SPARSE_RESIDENCY,
                vk::BufferCreateFlags::SPARSE_ALIASED,
                vk::BufferCreateFlags::DEVICE_ADDRESS_CAPTURE_REPLAY,
                vk::BufferCreateFlags::DESCRIPTOR_BUFFER_CAPTURE_REPLAY_EXT,
                vk::BufferCreateFlags::VIDEO_PROFILE_INDEPENDENT_KHR,
            ],
        ),
        prop::sample::select(vec![
            vk::BufferUsageFlags::TRANSFER_SRC,
            vk::BufferUsageFlags::UNIFORM_BUFFER | vk::BufferUsageFlags::STORAGE_BUFFER,
            vk::BufferUsageFlags::VERTEX_BUFFER,
            vk::BufferUsageFlags::SHADER_DEVICE_ADDRESS,
            vk::BufferUsageFlags::SHADER_DEVICE_ADDRESS | vk::BufferUsageFlags::STORAGE_BUFFER,
            vk::BufferUsageFlags::DESCRIPTOR_HEAP_EXT,
        ]),
        prop::option::weighted(
            0.3,
            prop::sample::select(vec![
                vk::BufferUsageFlags2::TRANSFER_DST,
                vk::BufferUsageFlags2::STORAGE_BUFFER,
                vk::BufferUsageFlags2::SHADER_DEVICE_ADDRESS,
                vk::BufferUsageFlags2::DESCRIPTOR_HEAP_EXT,
                vk::BufferUsageFlags2::MEMORY_DECOMPRESSION_EXT,
            ]),
        ),
        prop::option::weighted(0.2, handle_types()),
        sometimes(any::<bool>()),
        prop::bool::weighted(0.03),
    )
        .prop_map(
            |(flags, usage, usage2, external, dedicated_nv, buffer_collection)| BufferMake {
                flags,
                usage,
                usage2,
                external,
                dedicated_nv,
                buffer_collection,
            },
        )
}

fn image_flags() -> Vec<vk::ImageCreateFlags> {
    vec![
        vk::ImageCreateFlags::SPARSE_BINDING,
        vk::ImageCreateFlags::SPARSE_RESIDENCY,
        vk::ImageCreateFlags::SPARSE_ALIASED,
        vk::ImageCreateFlags::DISJOINT,
        vk::ImageCreateFlags::DESCRIPTOR_HEAP_CAPTURE_REPLAY_EXT,
        vk::ImageCreateFlags::MUTABLE_FORMAT,
        vk::ImageCreateFlags::ALIAS,
    ]
}

fn image_make() -> impl Strategy<Value = ImageMake> {
    (
        flags_of(vk::ImageCreateFlags::empty(), image_flags()),
        prop::option::weighted(
            0.2,
            flags_of(
                vk::ImageCreateFlags2KHR::empty(),
                image_flags()
                    .into_iter()
                    .map(|flag| vk::ImageCreateFlags2KHR::from_raw(u64::from(flag.as_raw())))
                    .collect(),
            ),
        ),
        prop::sample::select(vec![
            vk::ImageTiling::OPTIMAL,
            vk::ImageTiling::LINEAR,
            vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT,
        ]),
        prop::option::weighted(
            0.25,
            prop_oneof![
                6 => handle_types(),
                1 => Just(vk::ExternalMemoryHandleTypeFlags::ANDROID_HARDWARE_BUFFER_ANDROID),
                1 => Just(vk::ExternalMemoryHandleTypeFlags::SCREEN_BUFFER_QNX),
            ],
        ),
        sometimes(any::<bool>()),
        sometimes(any::<bool>()),
        sometimes(any::<bool>()),
        prop::option::weighted(
            0.15,
            (
                prop::sample::select(vec![
                    vk::StructureType::EXTERNAL_FORMAT_ANDROID,
                    vk::StructureType::EXTERNAL_FORMAT_QNX,
                    vk::StructureType::EXTERNAL_FORMAT_OHOS,
                ]),
                prop::sample::select(vec![0, 7]),
            ),
        ),
        prop::option::weighted(
            0.07,
            prop::sample::select(vec![
                vk::StructureType::BUFFER_COLLECTION_IMAGE_CREATE_INFO_FUCHSIA,
                vk::StructureType::IMPORT_METAL_TEXTURE_INFO_EXT,
                vk::StructureType::IMPORT_METAL_IO_SURFACE_INFO_EXT,
            ]),
        ),
    )
        .prop_map(
            |(
                flags,
                flags2,
                tiling,
                external,
                external_nv,
                dedicated_nv,
                swapchain,
                external_format,
                imported_from,
            )| ImageMake {
                flags,
                flags2,
                tiling,
                external,
                external_nv,
                dedicated_nv,
                swapchain,
                external_format,
                imported_from,
            },
        )
}

fn sizes() -> impl Strategy<Value = (u64, u64)> {
    (
        prop_oneof![
            3 => 1..=fake_device::BLOCK_SIZE / 8,
            1 => 1..=3 * fake_device::BLOCK_SIZE,
        ],
        prop_oneof![
            1 => Just(0u64),
            2 => 1..=256u64,
            1 => 257..=fake_device::BLOCK_SIZE / 2,
        ],
    )
}

fn setup() -> impl Strategy<Value = ResourceSetup> {
    (
        prop::sample::select(vec![1u64, 2, 16, 16, 256, 1024, 4096]),
        prop_oneof![2 => Just(0b111u32), 1 => 1..=0b111u32],
        prop::bool::weighted(0.1),
        prop::bool::weighted(0.05),
        any::<bool>(),
        prop::sample::select(vec![0u64, 1, 0x0100_0000_0000_0001]),
    )
        .prop_map(
            |(alignment, memory_type_bits, prefers, requires, export_needs_dedicated, modifier)| {
                ResourceSetup {
                    size: 0,
                    alignment,
                    memory_type_bits,
                    prefers_dedicated: prefers,
                    requires_dedicated: requires,
                    export_needs_dedicated,
                    drm_format_modifier: modifier,
                }
            },
        )
}

fn host_locations() -> Vec<MemoryLocation> {
    vec![MemoryLocation::CpuToGpu, MemoryLocation::GpuToCpu]
}

fn location() -> impl Strategy<Value = MemoryLocation> {
    let mut locations = host_locations();
    locations.extend([
        MemoryLocation::GpuOnly,
        MemoryLocation::custom(
            vk::MemoryPropertyFlags::empty(),
            vk::MemoryPropertyFlags::empty(),
        ),
        MemoryLocation::custom(
            vk::MemoryPropertyFlags::HOST_VISIBLE,
            vk::MemoryPropertyFlags::HOST_CACHED,
        ),
    ]);
    prop::sample::select(locations)
}

fn memory_type_bits() -> impl Strategy<Value = u32> {
    prop_oneof![
        8 => Just(u32::MAX),
        1 => any::<u32>(),
        1 => 0..=0b111u32,
    ]
}

fn failure() -> impl Strategy<Value = vk::VkResult> {
    prop::sample::select(vec![
        vk::VkResult::ERROR_OUT_OF_HOST_MEMORY,
        vk::VkResult::ERROR_UNKNOWN,
        vk::VkResult::ERROR_TOO_MANY_OBJECTS,
    ])
}

fn fault() -> impl Strategy<Value = Fault> {
    prop_oneof![
        12 => Just(Fault::None),
        1 => failure().prop_map(Fault::Creation),
        2 => failure().prop_map(Fault::ModifierQuery),
        2 => failure().prop_map(Fault::Allocation),
        3 => failure().prop_map(Fault::Map),
        2 => Just(Fault::NullMapping),
        3 => failure().prop_map(Fault::Bind),
    ]
}

fn create() -> impl Strategy<Value = Create> {
    (
        prop_oneof![
            buffer_make().prop_map(Make::Buffer),
            image_make().prop_map(Make::Image),
        ],
        sizes(),
        setup(),
        (
            location(),
            memory_type_bits(),
            prop::option::of(any::<bool>()),
        ),
        prop_oneof![
            10 => Just(vk::MemoryAllocateFlags::empty()),
            3 => Just(vk::MemoryAllocateFlags::DEVICE_ADDRESS),
            1 => Just(vk::MemoryAllocateFlags::ZERO_INITIALIZE_EXT),
            1 => Just(vk::MemoryAllocateFlags::DEVICE_MASK),
        ],
        prop_oneof![
            8 => Just(1u64),
            1 => Just(0u64),
            1 => Just(2u64),
            3 => Just(64u64),
            3 => Just(256u64),
            1 => Just(8192u64),
            1 => prop::sample::select(vec![3u64, 48]),
        ],
        any::<bool>(),
        fault(),
        prop::sample::select(host_locations()),
    )
        .prop_map(
            |(
                make,
                (buffer_size, padding),
                mut setup,
                (mut location, memory_type_bits, mut mapped),
                memory_allocate_flags,
                alignment,
                named,
                fault,
                host_location,
            )| {
                setup.size = buffer_size + padding;
                if matches!(fault, Fault::Map(_) | Fault::NullMapping) {
                    location = host_location;
                    mapped = Some(true);
                }
                Create {
                    make,
                    buffer_size,
                    setup,
                    location,
                    memory_type_bits,
                    mapped,
                    memory_allocate_flags,
                    alignment,
                    named,
                    fault,
                }
            },
        )
}

fn operations() -> impl Strategy<Value = (Vec<Op>, vk::MemoryAllocateFlags)> {
    (
        prop::collection::vec(
            prop_oneof![
                3 => create().prop_map(Op::Create),
                1 => (any::<Index>(), prop::bool::weighted(0.3))
                    .prop_map(|(target, mapping_held)| Op::Destroy { target, mapping_held }),
            ],
            1..=LONGEST_SEQUENCE,
        ),
        prop_oneof![
            10 => Just(vk::MemoryAllocateFlags::empty()),
            8 => Just(vk::MemoryAllocateFlags::DEVICE_ADDRESS),
            1 => Just(vk::MemoryAllocateFlags::DEVICE_MASK),
        ],
    )
}

const BUFFER_DEVICE_ADDRESS_USAGE: vk::BufferUsageFlags =
    vk::BufferUsageFlags::SHADER_DEVICE_ADDRESS.union(vk::BufferUsageFlags::DESCRIPTOR_HEAP_EXT);
const BUFFER_DEVICE_ADDRESS_USAGE2: vk::BufferUsageFlags2 =
    vk::BufferUsageFlags2::SHADER_DEVICE_ADDRESS.union(vk::BufferUsageFlags2::DESCRIPTOR_HEAP_EXT);

struct Expected {
    refusals: Vec<Refusal>,
    linear: bool,
    export: vk::ExternalMemoryHandleTypeFlags,
    device_address: bool,
}

fn image_flags_named(flags: vk::ImageCreateFlags) -> vk::ImageCreateFlags2KHR {
    vk::ImageCreateFlags2KHR::from_raw(u64::from(flags.as_raw()))
}

fn expected_of(create: &Create, allocator_flags: vk::MemoryAllocateFlags) -> Expected {
    let mut refusals = Vec::new();
    let mut refuse_if = |condition: bool, refusal: Refusal| {
        if condition {
            refusals.push(refusal);
        }
    };
    let expected = match &create.make {
        Make::Buffer(buffer) => {
            refuse_if(
                buffer.flags.intersects(
                    vk::BufferCreateFlags::SPARSE_BINDING
                        | vk::BufferCreateFlags::SPARSE_RESIDENCY
                        | vk::BufferCreateFlags::SPARSE_ALIASED,
                ),
                Refusal::SparseBuffer,
            );
            refuse_if(
                buffer
                    .flags
                    .contains(vk::BufferCreateFlags::DEVICE_ADDRESS_CAPTURE_REPLAY),
                Refusal::DeviceAddressCaptureReplay,
            );
            refuse_if(
                buffer
                    .flags
                    .contains(vk::BufferCreateFlags::DESCRIPTOR_BUFFER_CAPTURE_REPLAY_EXT),
                Refusal::DescriptorBufferCaptureReplay,
            );
            refuse_if(
                buffer.dedicated_nv == Some(true),
                Refusal::DedicatedBufferNv,
            );
            refuse_if(buffer.buffer_collection, Refusal::BufferCollectionBuffer);
            let device_address = match buffer.usage2 {
                Some(usage) => usage.intersects(BUFFER_DEVICE_ADDRESS_USAGE2),
                None => buffer.usage.intersects(BUFFER_DEVICE_ADDRESS_USAGE),
            };
            Expected {
                refusals: Vec::new(),
                linear: true,
                export: buffer.external.unwrap_or_default(),
                device_address,
            }
        }
        Make::Image(image) => {
            let flags = image.flags2.unwrap_or(image_flags_named(image.flags));
            refuse_if(
                flags.intersects(
                    vk::ImageCreateFlags2KHR::SPARSE_BINDING
                        | vk::ImageCreateFlags2KHR::SPARSE_RESIDENCY
                        | vk::ImageCreateFlags2KHR::SPARSE_ALIASED,
                ),
                Refusal::SparseImage,
            );
            refuse_if(
                flags.contains(vk::ImageCreateFlags2KHR::DISJOINT),
                Refusal::DisjointImage,
            );
            refuse_if(
                flags.contains(vk::ImageCreateFlags2KHR::DESCRIPTOR_BUFFER_CAPTURE_REPLAY_EXT),
                Refusal::ImageCaptureReplay,
            );
            let export = image.external.unwrap_or_default();
            refuse_if(
                export.contains(vk::ExternalMemoryHandleTypeFlags::ANDROID_HARDWARE_BUFFER_ANDROID),
                Refusal::AndroidHardwareBuffer,
            );
            refuse_if(
                export.contains(vk::ExternalMemoryHandleTypeFlags::SCREEN_BUFFER_QNX),
                Refusal::ScreenBuffer,
            );
            refuse_if(image.external_nv == Some(true), Refusal::ExternalImageNv);
            refuse_if(image.dedicated_nv == Some(true), Refusal::DedicatedImageNv);
            refuse_if(image.swapchain == Some(true), Refusal::Swapchain);
            if let Some((s_type, external_format)) = image.external_format {
                let refusal = match s_type {
                    vk::StructureType::EXTERNAL_FORMAT_ANDROID => Refusal::ExternalFormatAndroid,
                    vk::StructureType::EXTERNAL_FORMAT_QNX => Refusal::ExternalFormatQnx,
                    _ => Refusal::ExternalFormatOhos,
                };
                refuse_if(external_format != 0, refusal);
            }
            if let Some(s_type) = image.imported_from {
                let refusal = match s_type {
                    vk::StructureType::BUFFER_COLLECTION_IMAGE_CREATE_INFO_FUCHSIA => {
                        Refusal::BufferCollectionImage
                    }
                    vk::StructureType::IMPORT_METAL_TEXTURE_INFO_EXT => Refusal::MetalTexture,
                    _ => Refusal::MetalIoSurface,
                };
                refuse_if(true, refusal);
            }
            Expected {
                refusals: Vec::new(),
                linear: image.tiling == vk::ImageTiling::LINEAR
                    || (image.tiling == vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT
                        && create.setup.drm_format_modifier == 0),
                export,
                device_address: false,
            }
        }
    };
    refuse_if(
        create.alignment != 0 && !create.alignment.is_power_of_two(),
        Refusal::Alignment,
    );
    refuse_if(
        create
            .memory_allocate_flags
            .contains(vk::MemoryAllocateFlags::DEVICE_MASK),
        Refusal::DeviceMaskInTheDescription,
    );
    refuse_if(
        allocator_flags.contains(vk::MemoryAllocateFlags::DEVICE_MASK),
        Refusal::DeviceMaskOfTheAllocator,
    );
    Expected {
        refusals,
        ..expected
    }
}

fn buffer_chain(buffer: &BufferMake) -> Chain {
    let mut nodes = Vec::new();
    if let Some(usage) = buffer.usage2 {
        nodes.push(Node::Usage2(
            vk::BufferUsageFlags2CreateInfo::default().usage(usage),
        ));
    }
    if let Some(handle_types) = buffer.external {
        nodes.push(Node::ExternalBuffer(
            vk::ExternalMemoryBufferCreateInfo::default().handle_types(handle_types),
        ));
    }
    if let Some(dedicated) = buffer.dedicated_nv {
        nodes.push(Node::DedicatedBufferNv(
            vk::DedicatedAllocationBufferCreateInfoNV::default().dedicated_allocation(dedicated),
        ));
    }
    if buffer.buffer_collection {
        nodes.push(tagged(
            vk::StructureType::BUFFER_COLLECTION_BUFFER_CREATE_INFO_FUCHSIA,
        ));
    }
    Chain(nodes)
}

fn image_chain(image: &ImageMake) -> Chain {
    let mut nodes = Vec::new();
    if let Some(flags) = image.flags2 {
        nodes.push(Node::Flags2(
            vk::ImageCreateFlags2CreateInfoKHR::default().flags(flags),
        ));
    }
    if let Some(handle_types) = image.external {
        nodes.push(Node::ExternalImage(
            vk::ExternalMemoryImageCreateInfo::default().handle_types(handle_types),
        ));
    }
    if let Some(non_empty) = image.external_nv {
        let handle_types = if non_empty {
            vk::ExternalMemoryHandleTypeFlagsNV::OPAQUE_WIN32
        } else {
            vk::ExternalMemoryHandleTypeFlagsNV::empty()
        };
        nodes.push(Node::ExternalImageNv(
            vk::ExternalMemoryImageCreateInfoNV::default().handle_types(handle_types),
        ));
    }
    if let Some(dedicated) = image.dedicated_nv {
        nodes.push(Node::DedicatedImageNv(
            vk::DedicatedAllocationImageCreateInfoNV::default().dedicated_allocation(dedicated),
        ));
    }
    if let Some(with_swapchain) = image.swapchain {
        let swapchain = if with_swapchain {
            vk::SwapchainKHR::from_raw(0x5a)
        } else {
            vk::SwapchainKHR::null()
        };
        nodes.push(Node::Swapchain(
            vk::ImageSwapchainCreateInfoKHR::default().swapchain(swapchain),
        ));
    }
    if let Some((s_type, external_format)) = image.external_format {
        nodes.push(Node::ExternalFormat(ExternalFormat {
            s_type,
            p_next: ptr::null_mut(),
            external_format,
        }));
    }
    if let Some(s_type) = image.imported_from {
        nodes.push(tagged(s_type));
    }
    Chain(nodes)
}

fn location_flags(location: MemoryLocation) -> (vk::MemoryPropertyFlags, vk::MemoryPropertyFlags) {
    let host = vk::MemoryPropertyFlags::HOST_VISIBLE | vk::MemoryPropertyFlags::HOST_COHERENT;
    match location {
        MemoryLocation::GpuOnly => (
            vk::MemoryPropertyFlags::DEVICE_LOCAL,
            vk::MemoryPropertyFlags::DEVICE_LOCAL,
        ),
        MemoryLocation::CpuToGpu => (host, host | vk::MemoryPropertyFlags::DEVICE_LOCAL),
        MemoryLocation::GpuToCpu => (host, host | vk::MemoryPropertyFlags::HOST_CACHED),
        MemoryLocation::Custom {
            required,
            preferred,
        } => (required, preferred),
    }
}

fn mapped_by(create: &Create) -> bool {
    let host_visible_location = match create.location {
        MemoryLocation::GpuOnly => false,
        MemoryLocation::CpuToGpu | MemoryLocation::GpuToCpu => true,
        MemoryLocation::Custom { required, .. } => {
            required.contains(vk::MemoryPropertyFlags::HOST_VISIBLE)
        }
    };
    create.mapped.unwrap_or(host_visible_location)
}

fn chosen_memory_type(location: MemoryLocation, memory_type_bits: u32) -> Option<u32> {
    let (required, preferred) = location_flags(location);
    let properties = FakeDevice::memory_properties();
    (0..properties.memory_type_count)
        .filter(|&index| {
            memory_type_bits & (1 << index) != 0
                && properties.memory_types[index as usize]
                    .property_flags
                    .contains(required)
        })
        .min_by_key(|&index| {
            let missing = preferred & !properties.memory_types[index as usize].property_flags;
            (missing.as_raw().count_ones(), index)
        })
}

struct Live {
    raw: u64,
    kind: ResourceKind,
    allocation: Allocation,
    required_size: u64,
    linear: bool,
}

struct Run<'f> {
    fake: &'f FakeDevice,
    allocator: Allocator,
    allocator_flags: vk::MemoryAllocateFlags,
    live: Vec<Live>,
    outcomes: Outcomes,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct EmptyBlock {
    memory_type_index: u32,
    flags: vk::MemoryAllocateFlags,
    size: u64,
}

fn empty_shared_blocks(allocator: &Allocator) -> HashMap<vk::DeviceMemory, EmptyBlock> {
    allocator
        .snapshot()
        .memory_types
        .iter()
        .flat_map(|memory_type| {
            memory_type.blocks.iter().map(|block| {
                (
                    block,
                    EmptyBlock {
                        memory_type_index: memory_type.memory_type_index,
                        flags: block.memory_allocate_flags,
                        size: block.size,
                    },
                )
            })
        })
        .filter(|(block, _)| block.allocated_region_count == 0 && !block.dedicated)
        .map(|(block, empty)| (block.memory, empty))
        .collect()
}

fn has_a_shared_block_for(
    allocator: &Allocator,
    memory_type_index: u32,
    flags: vk::MemoryAllocateFlags,
    linear: bool,
) -> bool {
    let class = if linear {
        AllocationResourceClass::Linear
    } else {
        AllocationResourceClass::Optimal
    };
    allocator
        .snapshot()
        .memory_types
        .iter()
        .filter(|memory_type| memory_type.memory_type_index == memory_type_index)
        .flat_map(|memory_type| &memory_type.blocks)
        .any(|block| {
            !block.dedicated
                && block.memory_allocate_flags == flags
                && (block.allocated_region_count == 0 || block.resource_class == class)
        })
}

enum Expectation {
    Success,
    Error(AllocationError, Option<Stage>),
    ErrorIfCalled {
        error: AllocationError,
        stage: Stage,
        allocation: bool,
        shared_block_existed: bool,
    },
}

impl Run<'_> {
    fn count(&mut self, event: Event) {
        *self.outcomes.entry(event).or_default() += 1;
    }

    fn check_no_misuse(&self, context: &str) -> Result<(), TestCaseError> {
        let misuse = self.fake.misuse();
        ensure!(
            misuse.is_empty(),
            "{context}: the fake device saw misuse:\n{}",
            misuse.join("\n")
        );
        Ok(())
    }

    fn check_nothing_left_by(
        &self,
        context: &str,
        resources_before: &HashMap<u64, fake_device::ResourceObject>,
        memory_before: &HashSet<vk::DeviceMemory>,
        empty_before: &HashMap<vk::DeviceMemory, EmptyBlock>,
        replaced_in: Option<(u32, vk::MemoryAllocateFlags)>,
        live_before: usize,
    ) -> Result<usize, TestCaseError> {
        ensure!(
            self.fake.resources() == *resources_before,
            "{context}: the resources of the device changed: {:?} became {:?}",
            resources_before,
            self.fake.resources()
        );
        ensure!(
            self.allocator.live_allocation_count() == live_before,
            "{context}: {} allocations are live instead of {live_before}",
            self.allocator.live_allocation_count()
        );
        let replaced =
            self.check_freed_memory(context, memory_before, empty_before, replaced_in)?;
        let memory_after: HashSet<_> = self.fake.memory_objects().into_keys().collect();
        let empty = empty_shared_blocks(&self.allocator);
        for memory in memory_after.difference(memory_before) {
            ensure!(
                empty.contains_key(memory),
                "{context}: {memory:?} was allocated and is not an empty shared block"
            );
        }
        Ok(replaced)
    }

    fn check_freed_memory(
        &self,
        context: &str,
        memory_before: &HashSet<vk::DeviceMemory>,
        empty_before: &HashMap<vk::DeviceMemory, EmptyBlock>,
        replaced_in: Option<(u32, vk::MemoryAllocateFlags)>,
    ) -> Result<usize, TestCaseError> {
        let memory_after: HashSet<_> = self.fake.memory_objects().into_keys().collect();
        let empty_after = empty_shared_blocks(&self.allocator);
        let mut replaced = HashSet::new();
        for memory in memory_before.difference(&memory_after) {
            let before = empty_before.get(memory).copied();
            let Some(freed) =
                before.filter(|block| replaced_in == Some((block.memory_type_index, block.flags)))
            else {
                return Err(TestCaseError::fail(format!(
                    "{context}: {memory:?} was freed, which was the empty shared block \
                     {before:?} before the call, while only an empty shared block of the \
                     memory type and flags {replaced_in:?} may be replaced"
                )));
            };
            ensure!(
                empty_after.values().any(|block| {
                    block.memory_type_index == freed.memory_type_index
                        && block.flags == freed.flags
                        && block.size > freed.size
                }),
                "{context}: the empty block {memory:?} ({freed:?}) was freed, and no larger \
                 empty block of its memory type and flags is kept: {empty_after:?}"
            );
            ensure!(
                replaced.insert((freed.memory_type_index, freed.flags)),
                "{context}: more than one empty block of memory type {} with {:?} was freed",
                freed.memory_type_index,
                freed.flags
            );
        }
        Ok(replaced.len())
    }

    fn expectation(
        &self,
        create: &Create,
        expected: &Expected,
        memory_type: Option<u32>,
        flags: vk::MemoryAllocateFlags,
    ) -> Expectation {
        if !expected.refusals.is_empty() {
            return Expectation::Error(AllocationError::InvalidAllocationCreateDesc, None);
        }
        let is_drm_image = matches!(
            &create.make,
            Make::Image(image) if image.tiling == vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT
        );
        let own_memory = create.setup.requires_dedicated
            || create.setup.prefers_dedicated
            || !expected.export.is_empty()
            || flags.contains(vk::MemoryAllocateFlags::ZERO_INITIALIZE_EXT);
        let shared_block_existed = memory_type.is_some_and(|memory_type| {
            has_a_shared_block_for(&self.allocator, memory_type, flags, expected.linear)
        });
        let pending = |error, own: Stage, shared: Stage, allocation: bool| {
            if own_memory {
                Expectation::Error(error, Some(own))
            } else {
                Expectation::ErrorIfCalled {
                    error,
                    stage: shared,
                    allocation,
                    shared_block_existed,
                }
            }
        };
        match create.fault {
            Fault::Creation(result) => {
                Expectation::Error(AllocationError::Vulkan(result), Some(Stage::Creation))
            }
            Fault::ModifierQuery(result) if is_drm_image => {
                Expectation::Error(AllocationError::Vulkan(result), Some(Stage::ModifierQuery))
            }
            _ if memory_type.is_none() => {
                Expectation::Error(AllocationError::NoCompatibleMemoryType, None)
            }
            Fault::Allocation(result) => pending(
                AllocationError::Vulkan(result),
                Stage::OwnMemoryAllocation,
                Stage::SharedBlockAllocation,
                true,
            ),
            Fault::Map(result) => pending(
                AllocationError::Vulkan(result),
                Stage::OwnMemoryMap,
                Stage::SharedBlockMap,
                false,
            ),
            Fault::NullMapping => pending(
                AllocationError::MappingFailed,
                Stage::NullMapping,
                Stage::NullMapping,
                false,
            ),
            Fault::Bind(result) => {
                Expectation::Error(AllocationError::Vulkan(result), Some(Stage::Bind))
            }
            Fault::None | Fault::ModifierQuery(_) => Expectation::Success,
        }
    }

    unsafe fn create(&mut self, create: &Create) -> Result<(), TestCaseError> {
        let expected = expected_of(create, self.allocator_flags);
        let mut flags = create.memory_allocate_flags | self.allocator_flags;
        if expected.device_address {
            flags |= vk::MemoryAllocateFlags::DEVICE_ADDRESS;
        }
        let memory_type_bits = create.setup.memory_type_bits & create.memory_type_bits;
        let memory_type = chosen_memory_type(create.location, memory_type_bits);
        let expectation = self.expectation(create, &expected, memory_type, flags);

        self.fake.set_resource_setup(create.setup);
        match create.fault {
            Fault::None => {}
            Fault::Creation(result) => self.fake.fail_next_resource_creation(result),
            Fault::ModifierQuery(result) => self.fake.fail_next_modifier_query(result),
            Fault::Allocation(result) => self.fake.fail_next_allocation(result),
            Fault::Map(result) => self.fake.fault_next_map(MapFault::Fails(result)),
            Fault::NullMapping => self.fake.fault_next_map(MapFault::ReturnsNull),
            Fault::Bind(result) => self.fake.fail_next_bind(result),
        }
        let name = create.named.then_some("resource");
        let mut desc = ResourceAllocationDesc {
            name,
            memory_type_bits: create.memory_type_bits,
            memory_allocate_flags: create.memory_allocate_flags,
            alignment: create.alignment,
            ..ResourceAllocationDesc::new(create.location)
        };
        if let Some(mapped) = create.mapped {
            desc.mapped = mapped;
        }
        let resources_before = self.fake.resources();
        let memory_before: HashSet<_> = self.fake.memory_objects().into_keys().collect();
        let empty_before = empty_shared_blocks(&self.allocator);
        let live_before = self.allocator.live_allocation_count();
        let calls_before = self.fake.calls();

        let (kind, result) = match &create.make {
            Make::Buffer(buffer) => {
                let mut chain = buffer_chain(buffer);
                let mut info = vk::BufferCreateInfo::default()
                    .flags(buffer.flags)
                    .size(create.buffer_size)
                    .usage(buffer.usage);
                info.p_next = chain.link();
                let result = unsafe { self.allocator.create_buffer(&info, desc) };
                (
                    ResourceKind::Buffer,
                    result.map(|(buffer, allocation)| (buffer.as_raw(), allocation)),
                )
            }
            Make::Image(image) => {
                let mut chain = image_chain(image);
                let mut info = vk::ImageCreateInfo::default()
                    .flags(image.flags)
                    .image_type(vk::ImageType::_2D)
                    .format(vk::Format::R8G8B8A8_UNORM)
                    .extent(vk::Extent3D {
                        width: 16,
                        height: 16,
                        depth: 1,
                    })
                    .mip_levels(1)
                    .array_layers(1)
                    .tiling(image.tiling)
                    .usage(vk::ImageUsageFlags::SAMPLED);
                info.p_next = chain.link();
                let result = unsafe { self.allocator.create_image(&info, desc) };
                (
                    ResourceKind::Image,
                    result.map(|(image, allocation)| (image.as_raw(), allocation)),
                )
            }
        };
        self.fake.clear_faults();
        let context = format!(
            "{create:?} with the allocator flags {:?}",
            self.allocator_flags
        );
        self.check_no_misuse(&context)?;
        let calls_after = self.fake.calls();

        let expected_error = match expectation {
            Expectation::Success => None,
            Expectation::Error(error, stage) => Some((error, stage)),
            Expectation::ErrorIfCalled {
                error,
                stage,
                allocation,
                shared_block_existed,
            } => {
                let called = if allocation {
                    calls_after.allocate > calls_before.allocate
                } else {
                    calls_after.map > calls_before.map
                };
                ensure!(
                    called || shared_block_existed || !allocation,
                    "{context}: no shared block could take the allocation, and vkAllocateMemory \
                     was not called"
                );
                called.then_some((error, Some(stage)))
            }
        };

        let (raw, allocation) = match (result, expected_error) {
            (Ok(made), None) => made,
            (Err(error), Some((expected_error, stage))) => {
                ensure!(
                    error == expected_error,
                    "{context}: the error is {error:?} instead of {expected_error:?}"
                );
                if error == AllocationError::InvalidAllocationCreateDesc {
                    ensure!(
                        calls_after == calls_before,
                        "{context}: a refused description made Vulkan calls: {:?} became {:?}",
                        calls_before,
                        calls_after
                    );
                    if let [refusal] = expected.refusals[..] {
                        self.count(Event::RefusedOnlyFor(refusal));
                    }
                } else if error == AllocationError::NoCompatibleMemoryType {
                    self.count(Event::NoCompatibleMemoryType);
                }
                if let Some(stage) = stage {
                    self.count(Event::FailedAt(stage));
                }
                let allocated_a_block = calls_after.allocate > calls_before.allocate
                    && !matches!(create.fault, Fault::Allocation(_));
                let replaced = self.check_nothing_left_by(
                    &context,
                    &resources_before,
                    &memory_before,
                    &empty_before,
                    memory_type
                        .filter(|_| allocated_a_block)
                        .map(|memory_type| (memory_type, flags)),
                    live_before,
                )?;
                if replaced > 0 {
                    self.count(Event::EmptyBlockReplacedOnFailure);
                }
                return Ok(());
            }
            (Ok((raw, allocation)), Some((expected_error, _))) => {
                return Err(TestCaseError::fail(format!(
                    "{context}: made {raw:#x} in {allocation:?} instead of failing with \
                     {expected_error:?}"
                )));
            }
            (Err(error), None) => {
                return Err(TestCaseError::fail(format!(
                    "{context}: failed with {error:?}"
                )));
            }
        };
        let replaced = self.check_freed_memory(&context, &memory_before, &empty_before, None)?;
        ensure!(
            replaced == 0,
            "{context}: a successful call freed an empty block"
        );

        let resource = self
            .fake
            .resources()
            .get(&raw)
            .copied()
            .ok_or_else(|| TestCaseError::fail(format!("{context}: {raw:#x} is not live")))?;
        ensure!(
            resource.kind == kind,
            "{context}: {raw:#x} is a {:?}",
            resource.kind
        );
        ensure!(
            resource.bound == Some((allocation.memory(), allocation.offset())),
            "{context}: the resource is bound to {:?}, the allocation is at {:?} {}",
            resource.bound,
            allocation.memory(),
            allocation.offset()
        );
        let alignment = create.setup.alignment.max(create.alignment).max(1);
        ensure!(
            allocation.offset().is_multiple_of(alignment),
            "{context}: offset {} is not a multiple of {alignment}",
            allocation.offset()
        );
        ensure!(
            allocation.size() >= create.setup.size,
            "{context}: the allocation has {} bytes, the requirements {}",
            allocation.size(),
            create.setup.size
        );
        ensure!(
            Some(allocation.memory_type_index()) == memory_type,
            "{context}: the allocation is in memory type {} instead of {memory_type:?}",
            allocation.memory_type_index()
        );
        let (required, _) = location_flags(create.location);
        ensure!(
            allocation.memory_properties().contains(required),
            "{context}: the memory has the properties {:?}, without {required:?}",
            allocation.memory_properties()
        );
        let named = self
            .allocator
            .live_allocations()
            .into_iter()
            .find(|live| live.memory == allocation.memory() && live.offset == allocation.offset())
            .map(|live| live.name);
        ensure!(
            named == Some(name.map(str::to_string)),
            "{context}: the live allocation has the name {named:?} instead of {name:?}"
        );

        let dedicated = create.setup.requires_dedicated
            || create.setup.prefers_dedicated
            || !expected.export.is_empty();
        let chain = self
            .fake
            .chains()
            .get(&allocation.memory())
            .copied()
            .ok_or_else(|| TestCaseError::fail(format!("{context}: the memory is not live")))?;
        let expected_dedicated = dedicated.then(|| resource.handle(raw));
        ensure!(
            chain.dedicated == expected_dedicated,
            "{context}: vkAllocateMemory was given the dedicated resource {:?} instead of {:?}",
            chain.dedicated,
            expected_dedicated
        );
        let expected_export = (!expected.export.is_empty()).then_some(expected.export);
        ensure!(
            chain.export == expected_export,
            "{context}: vkAllocateMemory was given the export handle types {:?} instead of {:?}",
            chain.export,
            expected_export
        );
        let expected_flags = (!flags.is_empty()).then_some((flags, 0));
        ensure!(
            chain.flags == expected_flags,
            "{context}: vkAllocateMemory was given the flags {:?} instead of {:?}",
            chain.flags,
            expected_flags
        );
        let own_memory = dedicated || flags.contains(vk::MemoryAllocateFlags::ZERO_INITIALIZE_EXT);
        ensure!(
            allocation.is_dedicated() == own_memory,
            "{context}: is_dedicated is {} instead of {own_memory}",
            allocation.is_dedicated()
        );
        let host_visible = allocation
            .memory_properties()
            .contains(vk::MemoryPropertyFlags::HOST_VISIBLE);
        let mapped = mapped_by(create);
        ensure!(
            allocation.mapped_ptr().is_some() == (mapped && host_visible),
            "{context}: the mapped pointer is {:?} for mapped {mapped} in memory that is \
             {}host-visible",
            allocation.mapped_ptr(),
            if host_visible { "" } else { "not " }
        );
        let expected_class = if expected.linear {
            AllocationResourceClass::Linear
        } else {
            AllocationResourceClass::Optimal
        };
        let class = self
            .allocator
            .snapshot()
            .memory_types
            .iter()
            .flat_map(|memory_type| &memory_type.blocks)
            .find(|block| block.memory == allocation.memory())
            .map(|block| block.resource_class);
        ensure!(
            class == Some(expected_class),
            "{context}: the block of the allocation holds {class:?} instead of {expected_class:?}"
        );
        let start = allocation.offset();
        let end = start + create.setup.size;
        let mut shared_with_another = false;
        for other in &self.live {
            if other.allocation.memory() != allocation.memory() {
                continue;
            }
            ensure!(
                other.linear == expected.linear,
                "{context}: a resource that is {}linear shares {:?} with one that is not",
                if expected.linear { "" } else { "not " },
                allocation.memory()
            );
            let other_start = other.allocation.offset();
            let other_end = other_start + other.required_size;
            ensure!(
                end <= other_start || other_end <= start,
                "{context}: the resource takes [{start}, {end}) of {:?}, which overlaps \
                 [{other_start}, {other_end}) of {:#x}",
                allocation.memory(),
                other.raw
            );
            shared_with_another = true;
        }

        self.count_created(create, &expected, memory_type, own_memory, start);
        if shared_with_another {
            self.count(Event::SharedWithAnother);
        }
        if create.mapped.is_none() && host_visible {
            self.count(if mapped {
                Event::MappedByDefault
            } else {
                Event::HostVisibleMemoryUnmappedByDefault
            });
        }
        if create.mapped.is_none()
            && matches!(create.location, MemoryLocation::Custom { .. })
            && mapped
        {
            self.count(Event::CustomLocationMappedByDefault);
        }
        self.live.push(Live {
            raw,
            kind,
            allocation,
            required_size: create.setup.size,
            linear: expected.linear,
        });
        Ok(())
    }

    fn count_created(
        &mut self,
        create: &Create,
        expected: &Expected,
        memory_type: Option<u32>,
        own_memory: bool,
        offset: u64,
    ) {
        self.count(Event::Created);
        let setup = &create.setup;
        if setup.requires_dedicated {
            self.count(Event::DedicatedRequired);
        } else if setup.prefers_dedicated {
            self.count(Event::DedicatedPreferredOnly);
        } else if !expected.export.is_empty() && setup.export_needs_dedicated {
            self.count(Event::DedicatedForExport);
        }
        if !own_memory && create.alignment > setup.alignment.max(1) && offset > 0 {
            self.count(Event::AlignmentRaisedInASharedBlock);
        }
        if chosen_memory_type(create.location, setup.memory_type_bits) != memory_type {
            self.count(Event::MemoryTypeChangedByTheMask);
        }
        if expected.device_address
            && !(create.memory_allocate_flags | self.allocator_flags)
                .contains(vk::MemoryAllocateFlags::DEVICE_ADDRESS)
        {
            self.count(Event::DeviceAddressAdded);
        }
        match &create.make {
            Make::Buffer(buffer) => {
                if buffer.dedicated_nv == Some(false) {
                    self.count(Event::AcceptedDedicatedNvFalse);
                }
                let by_usage = buffer.usage.intersects(BUFFER_DEVICE_ADDRESS_USAGE);
                match buffer.usage2 {
                    Some(_) if expected.device_address && !by_usage => {
                        self.count(Event::DeviceAddressAddedByUsage2);
                    }
                    Some(_) if !expected.device_address && by_usage => {
                        self.count(Event::DeviceAddressRemovedByUsage2);
                    }
                    _ => {}
                }
            }
            Make::Image(image) => {
                self.count(Event::CreatedImage);
                if image.tiling == vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT {
                    self.count(if expected.linear {
                        Event::LinearDrmImage
                    } else {
                        Event::NonLinearDrmImage
                    });
                }
                if image.dedicated_nv == Some(false) {
                    self.count(Event::AcceptedDedicatedNvFalse);
                }
                if image.external_nv == Some(false) {
                    self.count(Event::AcceptedEmptyExternalNv);
                }
                if image.swapchain == Some(false) {
                    self.count(Event::AcceptedNullSwapchain);
                }
                if image.external_format.is_some_and(|(_, format)| format == 0) {
                    self.count(Event::AcceptedExternalFormatZero);
                }
                let refused_flags = vk::ImageCreateFlags::SPARSE_BINDING
                    | vk::ImageCreateFlags::SPARSE_RESIDENCY
                    | vk::ImageCreateFlags::SPARSE_ALIASED
                    | vk::ImageCreateFlags::DISJOINT
                    | vk::ImageCreateFlags::DESCRIPTOR_HEAP_CAPTURE_REPLAY_EXT;
                if image.flags2.is_some() && image.flags.intersects(refused_flags) {
                    self.count(Event::AcceptedFlags2WithoutTheRefusedFlags);
                }
            }
        }
    }

    unsafe fn destroy_live(&mut self, live: Live) -> Result<(), FakeFree> {
        let result = unsafe {
            match live.kind {
                ResourceKind::Buffer => self
                    .allocator
                    .destroy_buffer(vk::Buffer::from_raw(live.raw), live.allocation),
                ResourceKind::Image => self
                    .allocator
                    .destroy_image(vk::Image::from_raw(live.raw), live.allocation),
            }
        };
        result.map_err(|error| FakeFree {
            live: Live {
                allocation: error.allocation,
                ..live
            },
            error: error.error,
        })
    }

    unsafe fn destroy(&mut self, target: Index, mapping_held: bool) -> Result<(), TestCaseError> {
        if self.live.is_empty() {
            return Ok(());
        }
        let live = self.live.remove(target.index(self.live.len()));
        let raw = live.raw;
        let memory = live.allocation.memory();
        let context = format!(
            "destroying {:?} {raw:#x} in {:?}",
            live.kind, live.allocation
        );
        let held = mapping_held
            && live
                .allocation
                .memory_properties()
                .contains(vk::MemoryPropertyFlags::HOST_VISIBLE);
        let live = if held {
            unsafe { self.allocator.map_memory(&live.allocation) }
                .map_err(|e| TestCaseError::fail(format!("{context}: map_memory: {e}")))?;
            let refused = match unsafe { self.destroy_live(live) } {
                Ok(()) => {
                    return Err(TestCaseError::fail(format!(
                        "{context}: destroyed while a mapping is held"
                    )));
                }
                Err(refused) => refused,
            };
            ensure!(
                refused.error == AllocationError::StillMapped,
                "{context}: refused with {:?}",
                refused.error
            );
            ensure!(
                self.fake.resources().contains_key(&raw),
                "{context}: the resource was destroyed although its memory was not freed"
            );
            self.check_no_misuse(&context)?;
            self.count(Event::DestroyRefusedForAMapping);
            unsafe { self.allocator.unmap_memory(&refused.live.allocation) }
                .map_err(|e| TestCaseError::fail(format!("{context}: unmap_memory: {e}")))?;
            refused.live
        } else {
            live
        };
        let live_before = self.allocator.live_allocation_count();
        if let Err(refused) = unsafe { self.destroy_live(live) } {
            return Err(TestCaseError::fail(format!(
                "{context}: failed with {:?}",
                refused.error
            )));
        }
        self.check_no_misuse(&context)?;
        ensure!(
            !self.fake.resources().contains_key(&raw),
            "{context}: the resource is still live"
        );
        ensure!(
            self.allocator.live_allocation_count() + 1 == live_before,
            "{context}: the allocation was not freed"
        );
        let still_used = self
            .live
            .iter()
            .any(|other| other.allocation.memory() == memory);
        let memory_live = self.fake.memory_objects().contains_key(&memory);
        ensure!(
            still_used
                || !memory_live
                || empty_shared_blocks(&self.allocator).contains_key(&memory),
            "{context}: {memory:?} holds nothing and is neither freed nor an empty shared block"
        );
        ensure!(
            !still_used || memory_live,
            "{context}: {memory:?} was freed although other resources are bound to it"
        );
        self.count(Event::Destroyed);
        Ok(())
    }

    fn check_end(&self) -> Result<(), TestCaseError> {
        ensure!(
            self.fake.resources().is_empty(),
            "resources are left: {:?}",
            self.fake.resources()
        );
        ensure!(self.allocator.is_empty(), "allocations are left");
        let empty: HashSet<_> = empty_shared_blocks(&self.allocator).into_keys().collect();
        let memory: HashSet<_> = self.fake.memory_objects().into_keys().collect();
        ensure!(
            memory == empty,
            "after every resource was destroyed, the device holds {memory:?}, and the empty \
             shared blocks are {empty:?}"
        );
        for memory_type in self.allocator.snapshot().memory_types {
            let mut flags = Vec::new();
            for block in &memory_type.blocks {
                ensure!(
                    !flags.contains(&block.memory_allocate_flags),
                    "memory type {} keeps more than one empty block with {:?}",
                    memory_type.memory_type_index,
                    block.memory_allocate_flags
                );
                flags.push(block.memory_allocate_flags);
            }
        }
        self.check_no_misuse("at the end")
    }
}

struct FakeFree {
    live: Live,
    error: AllocationError,
}

fn run(
    operations: &[Op],
    allocator_flags: vk::MemoryAllocateFlags,
) -> Result<Outcomes, TestCaseError> {
    let fake = FakeDevice::new();
    let allocator = Allocator::new(AllocatorCreateDesc {
        memory_allocate_flags: allocator_flags,
        ..AllocatorCreateDesc {
            device: fake.device(),
            memory_properties: FakeDevice::memory_properties(),
            non_coherent_atom_size: fake_device::NON_COHERENT_ATOM_SIZE,
            block_size: fake_device::BLOCK_SIZE,
            memory_allocate_flags: vk::MemoryAllocateFlags::empty(),
        }
    });
    let mut run = Run {
        fake: &fake,
        allocator,
        allocator_flags,
        live: Vec::new(),
        outcomes: Outcomes::new(),
    };
    for operation in operations {
        unsafe {
            match operation {
                Op::Create(create) => run.create(create)?,
                Op::Destroy {
                    target,
                    mapping_held,
                } => run.destroy(*target, *mapping_held)?,
            }
        }
    }
    while let Some(live) = run.live.pop() {
        let context = format!("destroying {:#x} at the end", live.raw);
        if let Err(refused) = unsafe { run.destroy_live(live) } {
            return Err(TestCaseError::fail(format!(
                "{context}: {:?}",
                refused.error
            )));
        }
    }
    run.check_end()?;
    Ok(run.outcomes)
}

fn config() -> ProptestConfig {
    ProptestConfig {
        cases: 512,
        failure_persistence: None,
        ..ProptestConfig::default()
    }
}

proptest! {
    #![proptest_config(config())]

    #[test]
    fn resources_are_created_bound_and_destroyed_as_their_create_info_and_requirements_say(
        (operations, allocator_flags) in operations()
    ) {
        run(&operations, allocator_flags)?;
    }
}

#[test]
fn the_generated_cases_reach_every_outcome() {
    let mut runner = TestRunner::new_with_rng(
        ProptestConfig::default(),
        TestRng::deterministic_rng(RngAlgorithm::ChaCha),
    );
    let strategy = operations();
    let mut total = Outcomes::new();
    for _ in 0..COVERAGE_SEQUENCES {
        let (operations, allocator_flags) = strategy.new_tree(&mut runner).unwrap().current();
        for (event, count) in run(&operations, allocator_flags).unwrap() {
            *total.entry(event).or_default() += count;
        }
    }
    println!("{total:#?}");
    let rare: Vec<_> = every_event()
        .into_iter()
        .map(|event| (event, total.get(&event).copied().unwrap_or(0)))
        .filter(|&(_, count)| count < LEAST_COUNT_OF_AN_EVENT)
        .collect();
    assert!(
        rare.is_empty(),
        "reached fewer than {LEAST_COUNT_OF_AN_EVENT} times: {rare:?}"
    );
}

unsafe fn create_kind(allocator: &mut Allocator, kind: ResourceKind) -> (u64, Allocation) {
    let desc = ResourceAllocationDesc::new(MemoryLocation::GpuOnly);
    unsafe {
        match kind {
            ResourceKind::Buffer => allocator
                .create_buffer(
                    &vk::BufferCreateInfo::default()
                        .size(64)
                        .usage(vk::BufferUsageFlags::STORAGE_BUFFER),
                    desc,
                )
                .map(|(buffer, allocation)| (buffer.as_raw(), allocation)),
            ResourceKind::Image => allocator
                .create_image(
                    &vk::ImageCreateInfo::default()
                        .image_type(vk::ImageType::_2D)
                        .format(vk::Format::R8G8B8A8_UNORM)
                        .extent(vk::Extent3D {
                            width: 4,
                            height: 4,
                            depth: 1,
                        })
                        .mip_levels(1)
                        .array_layers(1)
                        .usage(vk::ImageUsageFlags::SAMPLED),
                    desc,
                )
                .map(|(image, allocation)| (image.as_raw(), allocation)),
        }
    }
    .expect("the fake device creates the resource")
}

unsafe fn destroy_kind(
    allocator: &mut Allocator,
    kind: ResourceKind,
    raw: u64,
    allocation: Allocation,
) -> Result<(), FreeError> {
    unsafe {
        match kind {
            ResourceKind::Buffer => allocator.destroy_buffer(vk::Buffer::from_raw(raw), allocation),
            ResourceKind::Image => allocator.destroy_image(vk::Image::from_raw(raw), allocation),
        }
    }
}

#[test]
fn a_uniform_buffer_is_created_in_host_coherent_memory_bound_to_it_and_mapped() {
    let fake = FakeDevice::new();
    let mut allocator = fake.allocator();
    let calls = fake.calls();
    let made = unsafe {
        allocator.create_buffer(
            &vk::BufferCreateInfo::default()
                .size(64)
                .usage(vk::BufferUsageFlags::UNIFORM_BUFFER),
            ResourceAllocationDesc::new(MemoryLocation::CpuToGpu),
        )
    };
    let (buffer, allocation) = made.expect("the fake device has the Vulkan 1.1 commands");
    assert_eq!(
        fake.calls().create_resource,
        calls.create_resource + 1,
        "one buffer is created"
    );
    assert_eq!(
        fake.resources().get(&buffer.as_raw()).and_then(|r| r.bound),
        Some((allocation.memory(), allocation.offset())),
        "the buffer is bound to its allocation"
    );
    assert_eq!(
        fake.chains()[&allocation.memory()].dedicated,
        None::<Dedicated>,
        "a buffer that does not ask for dedicated memory gets none"
    );
    assert_eq!(
        allocation.memory_type_index(),
        HOST_COHERENT,
        "CpuToGpu takes the host-coherent memory type"
    );
    assert!(
        allocation.mapped_ptr().is_some(),
        "a CpuToGpu buffer made with ResourceAllocationDesc::new is mapped"
    );
    unsafe { allocator.destroy_buffer(buffer, allocation) }.unwrap();
    assert!(fake.resources().is_empty(), "the buffer is destroyed");
    assert!(fake.misuse().is_empty(), "{:?}", fake.misuse());
}

#[test]
fn a_resource_is_kept_when_it_is_passed_with_an_allocation_of_another_allocator() {
    let fake = FakeDevice::new();
    let mut allocator = fake.allocator();
    let mut other = fake.allocator();
    for kind in [ResourceKind::Buffer, ResourceKind::Image] {
        let (raw, allocation) = unsafe { create_kind(&mut allocator, kind) };
        let foreign = unsafe { other.allocate(fake_device::desc(256, 16, DEVICE_LOCAL)) }.unwrap();
        let foreign_memory = foreign.memory();
        let calls = fake.calls();
        let refused = unsafe { destroy_kind(&mut allocator, kind, raw, foreign) }
            .expect_err("an allocation of another allocator is refused");
        assert_eq!(
            refused.error,
            AllocationError::InvalidAllocation,
            "the {kind:?} is passed with an allocation the allocator does not hold"
        );
        assert_eq!(
            refused.allocation.memory(),
            foreign_memory,
            "the refused allocation is handed back"
        );
        assert!(
            fake.resources().contains_key(&raw),
            "the {kind:?} is not destroyed when the allocation is refused"
        );
        assert_eq!(
            fake.calls(),
            calls,
            "nothing is called for a refused allocation of a {kind:?}"
        );
        assert_eq!(
            allocator.live_allocation_count(),
            1,
            "the allocation of the {kind:?} stays live"
        );
        unsafe { other.free(refused.allocation) }.unwrap();
        unsafe { destroy_kind(&mut allocator, kind, raw, allocation) }.unwrap();
        assert!(
            !fake.resources().contains_key(&raw),
            "the {kind:?} is destroyed with its own allocation"
        );
    }
    assert!(allocator.is_empty() && other.is_empty());
    assert!(fake.misuse().is_empty(), "{:?}", fake.misuse());
}

#[test]
fn a_null_resource_is_passed_with_an_allocation_that_is_then_freed() {
    let fake = FakeDevice::new();
    let mut allocator = fake.allocator();
    for kind in [ResourceKind::Buffer, ResourceKind::Image] {
        let allocation =
            unsafe { allocator.allocate(fake_device::desc(256, 16, DEVICE_LOCAL)) }.unwrap();
        let calls = fake.calls();
        unsafe { destroy_kind(&mut allocator, kind, 0, allocation) }
            .expect("a null resource is accepted");
        assert!(
            allocator.is_empty(),
            "the allocation passed with a null {kind:?} is freed"
        );
        assert_eq!(
            fake.calls().destroy_resource,
            calls.destroy_resource + 1,
            "the null {kind:?} is passed to vkDestroy*"
        );
    }
    assert!(fake.misuse().is_empty(), "{:?}", fake.misuse());
}

#[test]
fn a_resource_that_the_caller_created_and_bound_is_destroyed_with_its_allocation() {
    let fake = FakeDevice::new();
    let mut allocator = fake.allocator();
    let device = fake.device().clone();
    unsafe {
        let buffer = device
            .create_buffer(
                &vk::BufferCreateInfo::default()
                    .size(256)
                    .usage(vk::BufferUsageFlags::STORAGE_BUFFER),
                None,
            )
            .unwrap();
        let mut requirements = vk::MemoryRequirements2::default();
        device.get_buffer_memory_requirements2(
            &vk::BufferMemoryRequirementsInfo2::default().buffer(buffer),
            &mut requirements,
        );
        let allocation = allocator
            .allocate(AllocationCreateDesc::new(
                requirements.memory_requirements,
                MemoryLocation::GpuOnly,
                true,
            ))
            .unwrap();
        device
            .bind_buffer_memory(buffer, allocation.memory(), allocation.offset())
            .unwrap();

        let image = device
            .create_image(
                &vk::ImageCreateInfo::default()
                    .image_type(vk::ImageType::_2D)
                    .format(vk::Format::R8G8B8A8_UNORM)
                    .extent(vk::Extent3D {
                        width: 4,
                        height: 4,
                        depth: 1,
                    })
                    .mip_levels(1)
                    .array_layers(1)
                    .usage(vk::ImageUsageFlags::SAMPLED),
                None,
            )
            .unwrap();
        let mut image_requirements = vk::MemoryRequirements2::default();
        device.get_image_memory_requirements2(
            &vk::ImageMemoryRequirementsInfo2::default().image(image),
            &mut image_requirements,
        );
        let image_allocation = allocator
            .allocate(AllocationCreateDesc::new(
                image_requirements.memory_requirements,
                MemoryLocation::GpuOnly,
                false,
            ))
            .unwrap();
        device
            .bind_image_memory(image, image_allocation.memory(), image_allocation.offset())
            .unwrap();

        allocator.destroy_buffer(buffer, allocation).unwrap();
        assert!(
            !fake.resources().contains_key(&buffer.as_raw()),
            "the buffer is destroyed"
        );
        allocator.destroy_image(image, image_allocation).unwrap();
    }
    assert!(fake.resources().is_empty(), "the image is destroyed");
    assert!(allocator.is_empty(), "both allocations are freed");
    assert!(fake.misuse().is_empty(), "{:?}", fake.misuse());
}
