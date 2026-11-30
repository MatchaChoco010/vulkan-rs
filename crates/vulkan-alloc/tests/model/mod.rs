#![allow(dead_code)]

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::ptr::NonNull;

use proptest::prelude::*;
use proptest::strategy::Union;
use vulkan::vk;
use vulkan_alloc::{
    Allocation, AllocationCreateDesc, AllocationError, AllocationResourceClass, AllocationScheme,
    Allocator, AllocatorCreateDesc, AllocatorSnapshot, FreeError, LiveAllocation, MemoryLocation,
    MemoryRegionState,
};

use crate::fake_device::{
    Calls, Chain, Dedicated, FakeDevice, MapFault, MemoryObject, Synchronization, SynchronizedRange,
};

pub const SMALLEST_REMAINDER_KEPT_FREE: u64 = 256;

macro_rules! ensure {
    ($condition:expr, $($message:tt)*) => {
        if !$condition {
            return Err(format!($($message)*));
        }
    };
}

macro_rules! ensure_eq {
    ($left:expr, $right:expr, $($message:tt)*) => {
        match (&$left, &$right) {
            (left, right) => {
                if left != right {
                    return Err(format!(
                        "{}: {:?} is not {:?}",
                        format!($($message)*),
                        left,
                        right
                    ));
                }
            }
        }
    };
}

type Checked = Result<(), String>;

pub fn config(cases: u32) -> ProptestConfig {
    let cases = std::env::var("PROPTEST_CASES")
        .ok()
        .and_then(|cases| cases.parse().ok())
        .unwrap_or(cases);
    ProptestConfig {
        cases,
        failure_persistence: None,
        ..ProptestConfig::default()
    }
}

const LOCAL: vk::MemoryPropertyFlags = vk::MemoryPropertyFlags::DEVICE_LOCAL;
const VISIBLE: vk::MemoryPropertyFlags = vk::MemoryPropertyFlags::HOST_VISIBLE;
const COHERENT: vk::MemoryPropertyFlags = vk::MemoryPropertyFlags::HOST_COHERENT;
const CACHED: vk::MemoryPropertyFlags = vk::MemoryPropertyFlags::HOST_CACHED;
const PROTECTED: vk::MemoryPropertyFlags = vk::MemoryPropertyFlags::PROTECTED;
const AMD: vk::MemoryPropertyFlags = vk::MemoryPropertyFlags::DEVICE_COHERENT_AMD
    .union(vk::MemoryPropertyFlags::DEVICE_UNCACHED_AMD);

const NAMEABLE_FLAGS: [vk::MemoryPropertyFlags; 7] = [
    LOCAL,
    VISIBLE,
    COHERENT,
    CACHED,
    PROTECTED,
    vk::MemoryPropertyFlags::DEVICE_COHERENT_AMD,
    vk::MemoryPropertyFlags::DEVICE_UNCACHED_AMD,
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MemoryType {
    pub flags: vk::MemoryPropertyFlags,
    pub heap: u32,
}

impl MemoryType {
    pub const fn plain(flags: vk::MemoryPropertyFlags) -> Self {
        Self { flags, heap: 0 }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Heap {
    pub size: u64,
    pub tile_memory: bool,
}

const UNSIZED_HEAP: u32 = 0;
const TILE_MEMORY_HEAP: u32 = 1;
const SMALL_HEAP: u32 = 2;
const LARGE_HEAP: u32 = 3;
const HEAP_THAT_IS_NOT_REPORTED: u32 = 9;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct World {
    pub memory_types: Vec<MemoryType>,
    pub heaps: Vec<Heap>,
    pub block_size: u64,
    pub non_coherent_atom_size: u64,
    pub allocator_flags: vk::MemoryAllocateFlags,
}

impl World {
    pub fn plain() -> Self {
        Self {
            memory_types: vec![
                MemoryType::plain(LOCAL),
                MemoryType::plain(VISIBLE.union(COHERENT)),
                MemoryType::plain(VISIBLE.union(CACHED)),
            ],
            heaps: vec![Heap {
                size: 0,
                tile_memory: false,
            }],
            block_size: 4096,
            non_coherent_atom_size: 64,
            allocator_flags: vk::MemoryAllocateFlags::empty(),
        }
    }

    pub fn memory_properties(&self) -> vk::PhysicalDeviceMemoryProperties {
        let mut properties = vk::PhysicalDeviceMemoryProperties {
            memory_type_count: self.memory_types.len() as u32,
            memory_heap_count: self.heaps.len() as u32,
            ..Default::default()
        };
        for (index, heap) in self.heaps.iter().enumerate() {
            properties.memory_heaps[index].size = heap.size;
            if heap.tile_memory {
                properties.memory_heaps[index].flags = vk::MemoryHeapFlags::TILE_MEMORY_QCOM;
            }
        }
        for (index, memory_type) in self.memory_types.iter().enumerate() {
            properties.memory_types[index].property_flags = memory_type.flags;
            properties.memory_types[index].heap_index = memory_type.heap;
        }
        properties
    }

    fn atom(&self) -> u64 {
        self.non_coherent_atom_size.max(1)
    }

    fn heap_of(&self, memory_type: &MemoryType) -> Option<&Heap> {
        self.heaps.get(memory_type.heap as usize)
    }

    fn is_tile_memory(&self, memory_type: &MemoryType) -> bool {
        self.heap_of(memory_type)
            .is_some_and(|heap| heap.tile_memory)
    }

    fn known_heap_size(&self, memory_type: u32) -> Option<u64> {
        self.heap_of(&self.memory_types[memory_type as usize])
            .map(|heap| heap.size)
            .filter(|&size| size != 0)
    }

    fn shared_block_size(&self, memory_type: u32) -> u64 {
        let block_size = self.block_size.max(1);
        match self.known_heap_size(memory_type) {
            Some(heap_size) => block_size.min((heap_size / 8).max(1)),
            None => block_size,
        }
    }

    fn new_shared_block_size(&self, memory_type: u32, size: u64, largest_block: u64) -> u64 {
        let shared = self.shared_block_size(memory_type);
        if size > shared / 2 {
            return size;
        }
        let mut block_size = shared;
        for _ in 0..3 {
            let half = block_size / 2;
            if half > largest_block && half >= 2 * size {
                block_size = half;
            } else {
                break;
            }
        }
        block_size
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Location {
    GpuOnly,
    CpuToGpu,
    GpuToCpu,
    Custom { required: u8, preferred: u8 },
}

fn nameable(mask: u8) -> vk::MemoryPropertyFlags {
    NAMEABLE_FLAGS
        .iter()
        .enumerate()
        .filter(|(bit, _)| mask >> bit & 1 == 1)
        .fold(vk::MemoryPropertyFlags::empty(), |all, (_, &flag)| {
            all.union(flag)
        })
}

impl Location {
    fn documented_flags(self) -> (vk::MemoryPropertyFlags, vk::MemoryPropertyFlags) {
        match self {
            Location::GpuOnly => (LOCAL, LOCAL),
            Location::CpuToGpu => (
                VISIBLE.union(COHERENT),
                VISIBLE.union(COHERENT).union(LOCAL),
            ),
            Location::GpuToCpu => (
                VISIBLE.union(COHERENT),
                VISIBLE.union(COHERENT).union(CACHED),
            ),
            Location::Custom {
                required,
                preferred,
            } => (nameable(required), nameable(preferred)),
        }
    }

    fn memory_location(self) -> MemoryLocation {
        match self {
            Location::GpuOnly => MemoryLocation::GpuOnly,
            Location::CpuToGpu => MemoryLocation::CpuToGpu,
            Location::GpuToCpu => MemoryLocation::GpuToCpu,
            Location::Custom {
                required,
                preferred,
            } => MemoryLocation::custom(nameable(required), nameable(preferred)),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Scheme {
    Managed,
    DedicatedBuffer,
    DedicatedImage,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Request {
    pub size: u64,
    pub alignment: u64,
    pub memory_type_bits: u32,
    pub location: Location,
    pub linear: bool,
    pub device_address: bool,
    pub device_mask: bool,
    pub zero_initialize: bool,
    pub export: bool,
    pub scheme: Scheme,
    pub named: bool,
    pub mapped: bool,
}

impl Request {
    pub const fn plain(size: u64, alignment: u64, memory_type_index: u32) -> Self {
        Self {
            size,
            alignment,
            memory_type_bits: 1 << memory_type_index,
            location: Location::Custom {
                required: 0,
                preferred: 0,
            },
            linear: true,
            device_address: false,
            device_mask: false,
            zero_initialize: false,
            export: false,
            scheme: Scheme::Managed,
            named: false,
            mapped: false,
        }
    }

    fn needs_its_own_memory(&self) -> bool {
        self.export || self.zero_initialize || self.scheme != Scheme::Managed
    }

    fn allocate_flags(&self) -> vk::MemoryAllocateFlags {
        let mut flags = vk::MemoryAllocateFlags::empty();
        if self.device_address {
            flags |= vk::MemoryAllocateFlags::DEVICE_ADDRESS;
        }
        if self.device_mask {
            flags |= vk::MemoryAllocateFlags::DEVICE_MASK;
        }
        if self.zero_initialize {
            flags |= vk::MemoryAllocateFlags::ZERO_INITIALIZE_EXT;
        }
        flags
    }

    fn export_handle_types(&self) -> vk::ExternalMemoryHandleTypeFlags {
        if self.export {
            vk::ExternalMemoryHandleTypeFlags::DMA_BUF_EXT
        } else {
            vk::ExternalMemoryHandleTypeFlags::empty()
        }
    }
}

pub fn documented_memory_type(world: &World, request: &Request) -> Option<u32> {
    documented_memory_type_without(world, request, &[])
}

pub fn documented_memory_type_without(
    world: &World,
    request: &Request,
    left_out: &[u32],
) -> Option<u32> {
    let (required, preferred) = request.location.documented_flags();
    let named = required.union(preferred);
    let candidates = world
        .memory_types
        .iter()
        .enumerate()
        .filter(|&(index, memory_type)| {
            index < 32
                && !left_out.contains(&(index as u32))
                && request.memory_type_bits >> index & 1 == 1
                && memory_type.flags.contains(required)
                && !world.is_tile_memory(memory_type)
                && (!memory_type.flags.intersects(AMD) || named.intersects(AMD))
                && (!memory_type.flags.contains(PROTECTED) || named.contains(PROTECTED))
        })
        .map(|(index, memory_type)| (index as u32, memory_type.flags))
        .collect::<Vec<_>>();
    let shared =
        |flags: vk::MemoryPropertyFlags| (flags.as_raw() & preferred.as_raw()).count_ones();
    let most = candidates.iter().map(|&(_, flags)| shared(flags)).max()?;
    candidates
        .iter()
        .find(|&&(_, flags)| flags.contains(preferred))
        .or_else(|| candidates.iter().find(|&&(_, flags)| shared(flags) == most))
        .map(|&(index, _)| index)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Pick {
    pub index: u16,
    pub any: bool,
}

impl Pick {
    pub const fn any(index: u16) -> Self {
        Self { index, any: true }
    }

    pub const fn fitting(index: u16) -> Self {
        Self { index, any: false }
    }

    fn among(self, count: usize) -> Option<usize> {
        (count > 0).then(|| usize::from(self.index) % count)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GuardUse {
    pub flush: bool,
    pub invalidate: bool,
    pub flush_range: bool,
    pub invalidate_range: bool,
    pub range_offset: u64,
    pub range_size: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Span {
    Inside { offset: u64, size: u64 },
    Given { offset: u64, size: u64 },
}

impl Span {
    fn resolve(self, length: u64) -> (u64, u64) {
        match self {
            Span::Inside { offset, size } => {
                let offset = offset % length.saturating_add(1);
                (offset, size % (length - offset).saturating_add(1))
            }
            Span::Given { offset, size } => (offset, size),
        }
    }
}

fn range_function(kind: Synchronization) -> &'static str {
    match kind {
        Synchronization::Flush => "flush_allocation_range",
        Synchronization::Invalidate => "invalidate_allocation_range",
    }
}

fn guard_range_function(kind: Synchronization) -> &'static str {
    match kind {
        Synchronization::Flush => "flush_range",
        Synchronization::Invalidate => "invalidate_range",
    }
}

struct GuardRange {
    kind: Synchronization,
    logged_before: usize,
    requested: Option<(u64, u64)>,
    event: String,
}

type GuardUsed = (usize, Vec<(Synchronization, usize)>, Vec<GuardRange>);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HandleUse {
    Free,
    MapMemory,
    Guard,
    MapPersistent,
    UnmapMemory,
    Flush,
    Invalidate,
    FlushRange,
    InvalidateRange,
}

pub const HANDLE_USES: [HandleUse; 9] = [
    HandleUse::Free,
    HandleUse::MapMemory,
    HandleUse::Guard,
    HandleUse::MapPersistent,
    HandleUse::UnmapMemory,
    HandleUse::Flush,
    HandleUse::Invalidate,
    HandleUse::FlushRange,
    HandleUse::InvalidateRange,
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Op {
    Allocate(Request),
    Free(Pick),
    MapMemory(Pick),
    UnmapMemory(Pick),
    MapPersistent(Pick),
    Guard(Pick, GuardUse),
    Flush(Pick),
    Invalidate(Pick),
    FlushRange(Pick, Span),
    InvalidateRange(Pick, Span),
    FreeAll,
    FreeEmptyBlocks,
    UseStale(Pick, HandleUse),
    UseForeign(Pick, HandleUse),
    FailNextAllocation(vk::VkResult),
    FaultNextMap(MapFault),
    FailNextSynchronization(vk::VkResult),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum OpKind {
    Allocate,
    Free,
    MapMemory,
    UnmapMemory,
    MapPersistent,
    Guard,
    Flush,
    Invalidate,
    FreeAll,
    UseStale,
    UseForeign,
    FailNextAllocation,
    FaultNextMap,
    FailNextSynchronization,
}

pub const OP_KINDS: [OpKind; 14] = [
    OpKind::Allocate,
    OpKind::Free,
    OpKind::MapMemory,
    OpKind::UnmapMemory,
    OpKind::MapPersistent,
    OpKind::Guard,
    OpKind::Flush,
    OpKind::Invalidate,
    OpKind::FreeAll,
    OpKind::UseStale,
    OpKind::UseForeign,
    OpKind::FailNextAllocation,
    OpKind::FaultNextMap,
    OpKind::FailNextSynchronization,
];

impl Op {
    pub fn kind(&self) -> OpKind {
        match self {
            Op::Allocate(_) => OpKind::Allocate,
            Op::Free(_) | Op::FreeEmptyBlocks => OpKind::Free,
            Op::MapMemory(_) => OpKind::MapMemory,
            Op::UnmapMemory(_) => OpKind::UnmapMemory,
            Op::MapPersistent(_) => OpKind::MapPersistent,
            Op::Guard(..) => OpKind::Guard,
            Op::Flush(_) | Op::FlushRange(..) => OpKind::Flush,
            Op::Invalidate(_) | Op::InvalidateRange(..) => OpKind::Invalidate,
            Op::FreeAll => OpKind::FreeAll,
            Op::UseStale(..) => OpKind::UseStale,
            Op::UseForeign(..) => OpKind::UseForeign,
            Op::FailNextAllocation(_) => OpKind::FailNextAllocation,
            Op::FaultNextMap(_) => OpKind::FaultNextMap,
            Op::FailNextSynchronization(_) => OpKind::FailNextSynchronization,
        }
    }
}

pub fn worlds() -> impl Strategy<Value = World> {
    let extra = prop_oneof![
        2 => Just(MemoryType::plain(LOCAL)),
        2 => Just(MemoryType::plain(VISIBLE.union(COHERENT))),
        2 => Just(MemoryType::plain(VISIBLE.union(CACHED))),
        2 => Just(MemoryType::plain(VISIBLE)),
        2 => Just(MemoryType::plain(LOCAL.union(VISIBLE).union(COHERENT))),
        1 => Just(MemoryType::plain(LOCAL.union(VISIBLE).union(COHERENT).union(CACHED))),
        1 => Just(MemoryType::plain(LOCAL.union(VISIBLE).union(CACHED))),
        2 => Just(MemoryType::plain(LOCAL.union(VISIBLE).union(COHERENT).union(AMD))),
        2 => Just(MemoryType::plain(LOCAL.union(PROTECTED))),
        1 => Just(MemoryType { flags: LOCAL, heap: TILE_MEMORY_HEAP }),
        1 => Just(MemoryType { flags: VISIBLE.union(COHERENT), heap: TILE_MEMORY_HEAP }),
    ];
    let heap = prop_oneof![
        6 => Just(UNSIZED_HEAP),
        4 => Just(SMALL_HEAP),
        1 => Just(LARGE_HEAP),
        1 => Just(HEAP_THAT_IS_NOT_REPORTED),
    ];
    let extra = (extra, heap).prop_map(|(mut memory_type, heap)| {
        if memory_type.heap != TILE_MEMORY_HEAP {
            memory_type.heap = heap;
        }
        memory_type
    });
    let memory_types = prop_oneof![
        5 => prop::collection::vec(extra.clone(), 0..=3)
            .prop_map(|mut memory_types| {
                memory_types.extend(World::plain().memory_types);
                memory_types
            })
            .prop_shuffle(),
        1 => prop::collection::vec(extra, 1..=6),
    ];
    (
        memory_types,
        prop::sample::select(vec![1u64, 300, 1000, 3000, 70_000]),
        prop_oneof![
            1 => Just(0u64),
            1 => Just(1u64),
            1 => Just(256u64),
            3 => Just(1024u64),
            6 => Just(4096u64),
            1 => Just(5000u64),
            3 => Just(65536u64),
        ],
        prop_oneof![
            1 => Just(0u64),
            2 => Just(1u64),
            2 => Just(16u64),
            4 => Just(64u64),
            2 => Just(256u64),
            1 => Just(4096u64),
        ],
        prop_oneof![
            24 => Just(vk::MemoryAllocateFlags::empty()),
            8 => Just(vk::MemoryAllocateFlags::DEVICE_ADDRESS),
            2 => Just(
                vk::MemoryAllocateFlags::DEVICE_ADDRESS
                    | vk::MemoryAllocateFlags::DEVICE_ADDRESS_CAPTURE_REPLAY
            ),
            2 => Just(vk::MemoryAllocateFlags::ZERO_INITIALIZE_EXT),
            1 => Just(vk::MemoryAllocateFlags::DEVICE_MASK),
        ],
    )
        .prop_map(
            |(memory_types, small_heap, block_size, non_coherent_atom_size, allocator_flags)| {
                World {
                    memory_types,
                    heaps: [0, 0, small_heap, u64::MAX]
                        .into_iter()
                        .enumerate()
                        .map(|(index, size)| Heap {
                            size,
                            tile_memory: index as u32 == TILE_MEMORY_HEAP,
                        })
                        .collect(),
                    block_size,
                    non_coherent_atom_size,
                    allocator_flags,
                }
            },
        )
}

fn sizes(block_size: u64) -> impl Strategy<Value = u64> {
    let block = block_size.clamp(1, 1 << 16);
    prop_oneof![
        8 => 1..=64u64,
        6 => 1..=(block / 8).max(1),
        3 => 1..=1024u64,
        2 => prop::sample::select(vec![255u64, 256, 257, 511, 512, 513]),
        3 => (prop::sample::select(vec![block / 4, block / 2, block]), -2i64..=2)
            .prop_map(|(base, delta)| base.saturating_add_signed(delta)),
        2 => block.saturating_sub(300)..=block,
        1 => block..=block * 3,
        1 => Just(0u64),
    ]
}

fn alignments() -> impl Strategy<Value = u64> {
    prop_oneof![
        8 => Just(1u64),
        1 => Just(0u64),
        5 => (1u32..=8).prop_map(|shift| 1u64 << shift),
        1 => (9u32..=17).prop_map(|shift| 1u64 << shift),
        1 => prop_oneof![
            (2u32..=17).prop_map(|shift| (1u64 << shift) - 1),
            (1u32..=17).prop_map(|shift| (1u64 << shift) + 1),
            prop::sample::select(vec![3u64, 6, 12, 48, 96, 1000, (1 << 63) + 1, u64::MAX]),
        ],
    ]
}

fn locations() -> impl Strategy<Value = Location> {
    prop_oneof![
        4 => Just(Location::GpuOnly),
        6 => Just(Location::CpuToGpu),
        4 => Just(Location::GpuToCpu),
        3 => (
            prop_oneof![
                6 => Just(0u8),
                3 => (0u32..7).prop_map(|bit| 1u8 << bit),
                1 => (any::<u8>(), any::<u8>()).prop_map(|(a, b)| a & b & 0x7f),
            ],
            any::<u8>(),
        )
            .prop_map(|(required, preferred)| Location::Custom {
                required,
                preferred: preferred & 0x7f,
            }),
        2 => Just(Location::Custom { required: 0, preferred: 0 }),
    ]
}

pub fn requests(world: &World) -> impl Strategy<Value = Request> + use<> {
    let memory_type_bits = prop_oneof![
        12 => Just(u32::MAX),
        3 => any::<u32>(),
        1 => (0u32..8).prop_map(|index| 1u32 << index),
        1 => Just(0u32),
    ];
    let scheme = prop_oneof![
        18 => Just(Scheme::Managed),
        1 => Just(Scheme::DedicatedBuffer),
        1 => Just(Scheme::DedicatedImage),
    ];
    (
        sizes(world.block_size),
        alignments(),
        memory_type_bits,
        locations(),
        prop::bool::weighted(0.85),
        prop::bool::weighted(0.1),
        prop::bool::weighted(0.02),
        prop::bool::weighted(0.06),
        prop::bool::weighted(0.05),
        scheme,
        prop::bool::weighted(0.3),
        prop::bool::weighted(0.35),
    )
        .prop_map(
            |(
                size,
                alignment,
                memory_type_bits,
                location,
                linear,
                device_address,
                device_mask,
                zero_initialize,
                export,
                scheme,
                named,
                mapped,
            )| Request {
                size,
                alignment,
                memory_type_bits,
                location,
                linear,
                device_address,
                device_mask,
                zero_initialize,
                export,
                scheme,
                named,
                mapped,
            },
        )
}

fn picks() -> impl Strategy<Value = Pick> {
    (any::<u16>(), prop::bool::weighted(0.25)).prop_map(|(index, any)| Pick { index, any })
}

fn spans() -> impl Strategy<Value = Span> {
    let given = || {
        prop_oneof![
            3 => 0..=5000u64,
            1 => prop::sample::select(vec![u64::MAX, u64::MAX - 1, 1 << 63]),
        ]
    };
    prop_oneof![
        3 => (any::<u64>(), any::<u64>()).prop_map(|(offset, size)| Span::Inside { offset, size }),
        2 => (given(), given()).prop_map(|(offset, size)| Span::Given { offset, size }),
    ]
}

fn handle_uses() -> impl Strategy<Value = HandleUse> {
    prop::sample::select(HANDLE_USES.to_vec())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mix {
    pub weights: [u32; OP_KINDS.len()],
}

impl Mix {
    pub const EVERYTHING: Self = Self {
        weights: [40, 12, 8, 8, 6, 8, 8, 8, 1, 3, 3, 2, 2, 3],
    };
}

pub fn mixes() -> impl Strategy<Value = Mix> {
    prop_oneof![
        1 => Just(Mix::EVERYTHING),
        2 => prop::array::uniform14(prop::bool::weighted(0.6)).prop_map(|enabled| {
            let mut weights = Mix::EVERYTHING.weights;
            for (weight, enabled) in weights.iter_mut().zip(enabled).skip(1) {
                if !enabled {
                    *weight = 0;
                }
            }
            Mix { weights }
        }),
    ]
}

pub fn ops(world: &World, mix: Mix) -> impl Strategy<Value = Op> + use<> {
    let guard_use = (
        any::<bool>(),
        any::<bool>(),
        any::<bool>(),
        any::<bool>(),
        prop_oneof![Just(0u64), 0..=64u64, 0..=5000u64, Just(u64::MAX)],
        prop_oneof![Just(0u64), 0..=64u64, 0..=5000u64, Just(u64::MAX)],
    )
        .prop_map(
            |(flush, invalidate, flush_range, invalidate_range, range_offset, range_size)| {
                GuardUse {
                    flush,
                    invalidate,
                    flush_range,
                    invalidate_range,
                    range_offset,
                    range_size,
                }
            },
        );
    let by_kind = |kind: OpKind| -> BoxedStrategy<Op> {
        match kind {
            OpKind::Allocate => requests(world).prop_map(Op::Allocate).boxed(),
            OpKind::Free => prop_oneof![
                11 => picks().prop_map(Op::Free),
                1 => Just(Op::FreeEmptyBlocks),
            ]
            .boxed(),
            OpKind::MapMemory => picks().prop_map(Op::MapMemory).boxed(),
            OpKind::UnmapMemory => picks().prop_map(Op::UnmapMemory).boxed(),
            OpKind::MapPersistent => picks().prop_map(Op::MapPersistent).boxed(),
            OpKind::Guard => (picks(), guard_use.clone())
                .prop_map(|(pick, guard_use)| Op::Guard(pick, guard_use))
                .boxed(),
            OpKind::Flush => prop_oneof![
                picks().prop_map(Op::Flush),
                (picks(), spans()).prop_map(|(pick, span)| Op::FlushRange(pick, span)),
            ]
            .boxed(),
            OpKind::Invalidate => prop_oneof![
                picks().prop_map(Op::Invalidate),
                (picks(), spans()).prop_map(|(pick, span)| Op::InvalidateRange(pick, span)),
            ]
            .boxed(),
            OpKind::FreeAll => Just(Op::FreeAll).boxed(),
            OpKind::UseStale => (picks(), handle_uses())
                .prop_map(|(pick, handle_use)| Op::UseStale(pick, handle_use))
                .boxed(),
            OpKind::UseForeign => (picks(), handle_uses())
                .prop_map(|(pick, handle_use)| Op::UseForeign(pick, handle_use))
                .boxed(),
            OpKind::FailNextAllocation => prop_oneof![
                2 => Just(vk::VkResult::ERROR_OUT_OF_DEVICE_MEMORY),
                1 => prop::sample::select(OTHER_ALLOCATION_FAILURES.to_vec()),
            ]
            .prop_map(Op::FailNextAllocation)
            .boxed(),
            OpKind::FaultNextMap => prop_oneof![
                Just(MapFault::ReturnsNull),
                prop::sample::select(MAP_FAILURES.to_vec()).prop_map(MapFault::Fails),
            ]
            .prop_map(Op::FaultNextMap)
            .boxed(),
            OpKind::FailNextSynchronization => {
                prop::sample::select(SYNCHRONIZATION_FAILURES.to_vec())
                    .prop_map(Op::FailNextSynchronization)
                    .boxed()
            }
        }
    };
    Union::new_weighted(
        OP_KINDS
            .iter()
            .zip(mix.weights)
            .filter(|&(_, weight)| weight > 0)
            .map(|(&kind, weight)| (weight, by_kind(kind)))
            .collect(),
    )
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Scenario {
    pub world: World,
    pub mix: Mix,
    pub ops: Vec<Op>,
}

pub fn scenarios(longest: usize) -> impl Strategy<Value = Scenario> {
    (worlds(), mixes()).prop_flat_map(move |(world, mix)| {
        prop::collection::vec(ops(&world, mix), 0..=longest).prop_map(move |ops| Scenario {
            world: world.clone(),
            mix,
            ops,
        })
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Aim {
    FailingSynchronizations,
    FaultyMaps,
    MappingOperationsInEveryState,
    MappingsThatShareABlock,
    StaleAndForeignHandles,
    BlocksAndFailedAllocations,
    MappedAllocationsWhoseMappingFails,
}

pub const AIMS: [Aim; 7] = [
    Aim::FailingSynchronizations,
    Aim::FaultyMaps,
    Aim::MappingOperationsInEveryState,
    Aim::MappingsThatShareABlock,
    Aim::StaleAndForeignHandles,
    Aim::BlocksAndFailedAllocations,
    Aim::MappedAllocationsWhoseMappingFails,
];

const AIMED: Pick = Pick::any(0);
const BESIDE_AIMED: Pick = Pick::any(1);

const MAPPED_STATES: [&[Op]; 5] = [
    &[Op::MapMemory(AIMED)],
    &[Op::MapMemory(AIMED), Op::MapMemory(AIMED)],
    &[Op::MapPersistent(AIMED)],
    &[Op::MapMemory(AIMED), Op::MapPersistent(AIMED)],
    &[
        Op::MapMemory(AIMED),
        Op::MapMemory(AIMED),
        Op::MapPersistent(AIMED),
    ],
];

fn memory_types_where(world: &World, wanted: impl Fn(&MemoryType) -> bool) -> Vec<u32> {
    world
        .memory_types
        .iter()
        .enumerate()
        .filter(|&(index, memory_type)| {
            index < 32
                && !world.is_tile_memory(memory_type)
                && !memory_type.flags.intersects(AMD)
                && !memory_type.flags.contains(PROTECTED)
                && wanted(memory_type)
        })
        .map(|(index, _)| index as u32)
        .collect()
}

fn has_room(world: &World, memory_type: &MemoryType) -> bool {
    world
        .heap_of(memory_type)
        .is_none_or(|heap| heap.size == 0 || heap.size >= 1 << 16)
}

fn aimed_request(memory_type: u32) -> impl Strategy<Value = Request> {
    (
        1..=512u64,
        (0u32..=8).prop_map(|shift| 1u64 << shift),
        any::<bool>(),
        any::<bool>(),
    )
        .prop_map(move |(size, alignment, linear, named)| Request {
            linear,
            named,
            ..Request::plain(size, alignment, memory_type)
        })
}

fn spans_inside(size: u64) -> impl Strategy<Value = Span> {
    prop_oneof![
        5 => (0..size, 1..=size).prop_map(move |(offset, length)| Span::Given {
            offset,
            size: length.min(size - offset),
        }),
        2 => (0..=size).prop_map(|offset| Span::Given { offset, size: 0 }),
        1 => Just(Span::Given { offset: 1, size: u64::MAX }),
        1 => spans(),
    ]
}

fn guard_uses_inside(size: u64) -> impl Strategy<Value = GuardUse> {
    (
        any::<bool>(),
        any::<bool>(),
        any::<bool>(),
        any::<bool>(),
        0..size,
        1..=size,
    )
        .prop_map(
            move |(flush, invalidate, flush_range, invalidate_range, range_offset, range_size)| {
                GuardUse {
                    flush,
                    invalidate,
                    flush_range,
                    invalidate_range,
                    range_offset,
                    range_size: range_size.min(size - range_offset),
                }
            },
        )
}

fn synchronizations_of(size: u64) -> impl Strategy<Value = Op> {
    prop_oneof![
        3 => Just(Op::Flush(AIMED)),
        3 => Just(Op::Invalidate(AIMED)),
        4 => spans_inside(size).prop_map(|span| Op::FlushRange(AIMED, span)),
        4 => spans_inside(size).prop_map(|span| Op::InvalidateRange(AIMED, span)),
        1 => guard_uses_inside(size).prop_map(|guard_use| Op::Guard(AIMED, guard_use)),
    ]
}

fn failing_synchronizations(memory_types: Vec<u32>) -> BoxedStrategy<Vec<Op>> {
    prop::sample::select(memory_types)
        .prop_flat_map(aimed_request)
        .prop_flat_map(|request| {
            (
                prop::sample::select(MAPPED_STATES.to_vec()),
                prop::collection::vec((synchronizations_of(request.size), any::<bool>()), 1..=3),
            )
                .prop_map(move |(state, failing)| {
                    let mut ops = vec![Op::Allocate(request)];
                    ops.extend_from_slice(state);
                    for (synchronization, swapped) in failing {
                        let [first, second] = SYNCHRONIZATION_FAILURES;
                        let failures = if swapped {
                            [second, first]
                        } else {
                            [first, second]
                        };
                        for failure in failures {
                            ops.push(Op::FailNextSynchronization(failure));
                            ops.push(synchronization);
                        }
                    }
                    ops
                })
        })
        .boxed()
}

fn faulty_maps(memory_types: Vec<u32>) -> BoxedStrategy<Vec<Op>> {
    let faults = vec![
        MapFault::ReturnsNull,
        MapFault::Fails(MAP_FAILURES[0]),
        MapFault::Fails(MAP_FAILURES[1]),
        MapFault::Fails(MAP_FAILURES[2]),
    ];
    prop::sample::select(memory_types)
        .prop_flat_map(aimed_request)
        .prop_flat_map(move |request| {
            let maps = prop_oneof![
                Just(Op::MapMemory(AIMED)),
                Just(Op::MapPersistent(AIMED)),
                guard_uses_inside(request.size).prop_map(|guard_use| Op::Guard(AIMED, guard_use)),
            ];
            prop::collection::vec((prop::sample::select(faults.clone()), maps), 2..=6).prop_map(
                move |faulty| {
                    let mut ops = vec![Op::Allocate(request)];
                    for (fault, map) in faulty {
                        ops.push(Op::FaultNextMap(fault));
                        ops.push(map);
                    }
                    ops
                },
            )
        })
        .boxed()
}

fn steps_that_keep_the_mapping_state(size: u64) -> impl Strategy<Value = Vec<Op>> {
    prop_oneof![
        3 => Just(vec![Op::Flush(AIMED)]),
        3 => Just(vec![Op::Invalidate(AIMED)]),
        3 => guard_uses_inside(size).prop_map(|guard_use| vec![Op::Guard(AIMED, guard_use)]),
        3 => Just(vec![Op::MapMemory(AIMED), Op::UnmapMemory(AIMED)]),
        3 => Just(vec![Op::UnmapMemory(AIMED), Op::MapMemory(AIMED)]),
        1 => spans_inside(size).prop_map(|span| vec![Op::FlushRange(AIMED, span)]),
        1 => spans_inside(size).prop_map(|span| vec![Op::InvalidateRange(AIMED, span)]),
        2 => Just(vec![Op::MapPersistent(AIMED)]),
        3 => Just(vec![Op::Free(AIMED)]),
        1 => Just(vec![Op::MapMemory(AIMED)]),
        1 => Just(vec![Op::UnmapMemory(AIMED)]),
    ]
}

fn mapping_operations_in_every_state(memory_types: Vec<u32>) -> BoxedStrategy<Vec<Op>> {
    let states = prop_oneof![
        2 => Just(Vec::new()),
        2 => Just(vec![Op::MapMemory(AIMED)]),
        6 => Just(vec![Op::MapMemory(AIMED), Op::MapMemory(AIMED)]),
        1 => Just(vec![Op::MapMemory(AIMED), Op::MapMemory(AIMED), Op::MapMemory(AIMED)]),
        2 => Just(vec![Op::MapPersistent(AIMED)]),
        2 => Just(vec![Op::MapMemory(AIMED), Op::MapPersistent(AIMED)]),
        1 => Just(MAPPED_STATES[4].to_vec()),
    ];
    let made_mapped = prop::bool::weighted(0.15);
    let neighbours = prop::option::weighted(
        0.75,
        (
            1..=256u64,
            prop::sample::select(vec![
                &[][..],
                &[Op::MapMemory(BESIDE_AIMED)][..],
                &[Op::MapPersistent(BESIDE_AIMED)][..],
            ]),
        ),
    );
    prop::sample::select(memory_types)
        .prop_flat_map(move |memory_type| {
            (
                aimed_request(memory_type),
                neighbours.clone(),
                states.clone(),
                made_mapped,
            )
                .prop_map(move |(request, neighbour, state, made_mapped)| {
                    let (request, state) = if made_mapped {
                        (
                            Request {
                                mapped: true,
                                ..request
                            },
                            Vec::new(),
                        )
                    } else {
                        (request, state)
                    };
                    let mut ops = vec![Op::Allocate(request)];
                    if let Some((size, mapping)) = neighbour {
                        ops.push(Op::Allocate(Request {
                            linear: request.linear,
                            ..Request::plain(size, 1, memory_type)
                        }));
                        ops.extend_from_slice(mapping);
                    }
                    ops.extend(state);
                    (request.size, ops)
                })
        })
        .prop_flat_map(|(size, setup)| {
            prop::collection::vec(steps_that_keep_the_mapping_state(size), 2..=12).prop_map(
                move |steps| {
                    let mut ops = setup.clone();
                    ops.extend(steps.into_iter().flatten());
                    ops
                },
            )
        })
        .boxed()
}

fn mappings_that_share_a_block(memory_types: Vec<u32>) -> BoxedStrategy<Vec<Op>> {
    let neighbour_mappings = prop::sample::select(vec![
        Op::MapMemory(BESIDE_AIMED),
        Op::MapPersistent(BESIDE_AIMED),
    ]);
    let uses = prop_oneof![
        Just(vec![Op::MapPersistent(AIMED), Op::Free(AIMED)]),
        neighbour_mappings.clone().prop_map(|mapping| vec![
            mapping,
            Op::MapMemory(AIMED),
            Op::UnmapMemory(AIMED)
        ]),
        (
            neighbour_mappings,
            prop::sample::select(vec![
                Op::MapMemory(AIMED),
                Op::MapPersistent(AIMED),
                Op::Guard(
                    AIMED,
                    GuardUse {
                        flush: true,
                        invalidate: true,
                        flush_range: false,
                        invalidate_range: false,
                        range_offset: 0,
                        range_size: 0,
                    }
                ),
            ]),
        )
            .prop_map(|(mapping, map)| vec![mapping, map]),
    ];
    (
        prop::sample::select(memory_types),
        1..=64u64,
        1..=64u64,
        any::<bool>(),
        uses,
        any::<bool>(),
    )
        .prop_map(
            |(memory_type, size, neighbour_size, linear, uses, then_allocate_mapped)| {
                let mut ops = vec![
                    Op::Allocate(Request {
                        linear,
                        ..Request::plain(size, 1, memory_type)
                    }),
                    Op::Allocate(Request {
                        linear,
                        ..Request::plain(neighbour_size, 1, memory_type)
                    }),
                ];
                ops.extend(uses);
                if then_allocate_mapped {
                    ops.push(Op::Allocate(Request {
                        linear,
                        mapped: true,
                        ..Request::plain(size, 1, memory_type)
                    }));
                }
                ops
            },
        )
        .boxed()
}

fn mapped_allocations_whose_mapping_fails(memory_types: Vec<u32>) -> BoxedStrategy<Vec<Op>> {
    let faults = vec![
        MapFault::ReturnsNull,
        MapFault::Fails(MAP_FAILURES[0]),
        MapFault::Fails(MAP_FAILURES[1]),
        MapFault::Fails(MAP_FAILURES[2]),
    ];
    (
        prop::sample::select(memory_types).prop_flat_map(aimed_request),
        prop::collection::vec((prop::sample::select(faults), 0..4u8), 1..=4),
    )
        .prop_map(|(request, attempts)| {
            let mapped = Request {
                mapped: true,
                ..request
            };
            let mut ops = Vec::new();
            for (fault, before) in attempts {
                let mapped = match before {
                    0 => mapped,
                    1 => {
                        ops.push(Op::Allocate(request));
                        mapped
                    }
                    2 => {
                        ops.extend([Op::Allocate(request), Op::Free(AIMED)]);
                        mapped
                    }
                    _ => Request {
                        scheme: Scheme::DedicatedBuffer,
                        ..mapped
                    },
                };
                ops.extend([
                    Op::FaultNextMap(fault),
                    Op::Allocate(mapped),
                    Op::Allocate(mapped),
                    Op::FreeAll,
                ]);
            }
            ops
        })
        .boxed()
}

fn stale_and_foreign_handles(memory_types: Vec<u32>) -> BoxedStrategy<Vec<Op>> {
    let releases = prop::sample::select(vec![&[Op::FreeAll][..], &[Op::FreeAll, Op::FreeAll][..]]);
    let uses = prop_oneof![
        3 => (0..3u16, handle_uses())
            .prop_map(|(index, handle_use)| Op::UseStale(Pick::any(index), handle_use)),
        1 => (0..3u16, handle_uses())
            .prop_map(|(index, handle_use)| Op::UseForeign(Pick::any(index), handle_use)),
    ];
    prop::collection::vec(
        prop::sample::select(memory_types).prop_flat_map(aimed_request),
        1..=3,
    )
    .prop_flat_map(move |requests| {
        (
            releases.clone(),
            0..=requests.len(),
            prop::collection::vec(uses.clone(), 3..=10),
        )
            .prop_map(move |(release, allocated_again, uses)| {
                let mut ops = requests
                    .iter()
                    .map(|&request| Op::Allocate(request))
                    .collect::<Vec<_>>();
                ops.extend_from_slice(release);
                ops.extend(
                    requests[..allocated_again]
                        .iter()
                        .map(|&request| Op::Allocate(request)),
                );
                ops.extend(uses);
                ops
            })
    })
    .boxed()
}

fn memory_types_to_try(world: &World, request: &Request) -> Vec<u32> {
    let mut left_out = Vec::new();
    while let Some(memory_type) = documented_memory_type_without(world, request, &left_out) {
        left_out.push(memory_type);
    }
    left_out
}

fn sizes_asked_for_a_new_block(world: &World, memory_type: u32, size: u64) -> usize {
    if world
        .allocator_flags
        .contains(vk::MemoryAllocateFlags::ZERO_INITIALIZE_EXT)
    {
        return 1;
    }
    let first = world.new_shared_block_size(memory_type, size, 0);
    let mut last = first;
    let mut asked = 1;
    for smaller in [first / 2, first / 4, first / 8, size] {
        if smaller >= size && smaller < last {
            last = smaller;
            asked += 1;
        }
    }
    asked
}

fn blocks_and_failed_allocations(world: &World, memory_types: Vec<u32>) -> BoxedStrategy<Vec<Op>> {
    let any_memory_type = Request {
        memory_type_bits: u32::MAX,
        ..Request::plain(1, 1, 0)
    };
    let out_of_memory_after = memory_types_to_try(world, &any_memory_type)
        .into_iter()
        .scan(0, |failures, memory_type| {
            *failures += sizes_asked_for_a_new_block(world, memory_type, 1);
            Some(*failures)
        })
        .collect::<Vec<_>>();
    let every_type_out_of_memory = out_of_memory_after.last().copied().unwrap_or(0);
    let last_type_tried_first = out_of_memory_after
        .len()
        .checked_sub(2)
        .map_or(0, |index| out_of_memory_after[index]);
    let heap_limited = memory_types_where(world, |memory_type| {
        world
            .heap_of(memory_type)
            .is_some_and(|heap| heap.size != 0 && heap.size < u64::MAX)
    })
    .into_iter()
    .map(|memory_type| (memory_type, world.known_heap_size(memory_type).unwrap()))
    .collect::<Vec<_>>();
    let roomy = memory_types.clone();
    let fallbacks_that_change_host_visibility = roomy
        .iter()
        .flat_map(|&first| roomy.iter().map(move |&then| (first, then)))
        .filter(|&(first, then)| {
            first < then
                && world.memory_types[first as usize].flags.contains(VISIBLE)
                    != world.memory_types[then as usize].flags.contains(VISIBLE)
        })
        .map(|(first, then)| (first, then, sizes_asked_for_a_new_block(world, first, 1)))
        .collect::<Vec<_>>();
    let world = world.clone();
    prop::sample::select(memory_types)
        .prop_flat_map(move |memory_type| {
            let small = Request::plain(1, 1, memory_type);
            let big = Request::plain(world.shared_block_size(memory_type) / 2 + 1, 1, memory_type);
            let full = Request::plain(world.shared_block_size(memory_type), 1, memory_type);
            let out_of_device_memory = vk::VkResult::ERROR_OUT_OF_DEVICE_MEMORY;
            let mut variants: Vec<(u32, BoxedStrategy<Vec<Op>>)> = vec![
                (
                    4,
                    prop_oneof![
                        1 => Just(None),
                        2 => Just(Some(out_of_device_memory)),
                        1 => prop::sample::select(OTHER_ALLOCATION_FAILURES.to_vec())
                            .prop_map(Some),
                    ]
                    .prop_map(move |retry| {
                        let mut ops = vec![
                            Op::Allocate(small),
                            Op::Free(AIMED),
                            Op::FailNextAllocation(out_of_device_memory),
                        ];
                        ops.extend(retry.map(Op::FailNextAllocation));
                        ops.push(Op::Allocate(Request {
                            scheme: Scheme::DedicatedBuffer,
                            ..small
                        }));
                        ops
                    })
                    .boxed(),
                ),
                (
                    3,
                    (
                        prop_oneof![
                            2 => Just(every_type_out_of_memory),
                            1 => Just(last_type_tried_first),
                            3 => 0..=every_type_out_of_memory,
                        ],
                        prop::option::weighted(
                            0.2,
                            prop::sample::select(OTHER_ALLOCATION_FAILURES.to_vec()),
                        ),
                        any::<bool>(),
                    )
                        .prop_map(move |(failures, other_failure, mapped)| {
                            let mut ops =
                                vec![Op::FailNextAllocation(out_of_device_memory); failures];
                            ops.extend(other_failure.map(Op::FailNextAllocation));
                            ops.push(Op::Allocate(Request {
                                mapped,
                                ..any_memory_type
                            }));
                            ops
                        })
                        .boxed(),
                ),
                (
                    3,
                    any::<bool>()
                        .prop_map(move |larger_emptied_last_again| {
                            let mut ops = Vec::new();
                            for larger_emptied_last in [true, larger_emptied_last_again] {
                                ops.extend([
                                    Op::Allocate(full),
                                    Op::FailNextAllocation(out_of_device_memory),
                                    Op::Allocate(small),
                                    Op::Free(if larger_emptied_last {
                                        BESIDE_AIMED
                                    } else {
                                        AIMED
                                    }),
                                    Op::Free(AIMED),
                                ]);
                            }
                            ops
                        })
                        .boxed(),
                ),
                (
                    2,
                    (prop::bool::weighted(0.3), any::<bool>())
                        .prop_map(move |(between, free_empty_blocks)| {
                            let mut ops =
                                vec![Op::Allocate(big), Op::Allocate(big), Op::Free(AIMED)];
                            if between {
                                ops.push(Op::Allocate(small));
                            }
                            ops.push(Op::Free(AIMED));
                            if free_empty_blocks {
                                ops.push(Op::FreeEmptyBlocks);
                            }
                            ops
                        })
                        .boxed(),
                ),
                (
                    2,
                    Just(vec![
                        Op::Allocate(small),
                        Op::Allocate(Request {
                            device_address: true,
                            ..small
                        }),
                        Op::Free(AIMED),
                        Op::Free(AIMED),
                    ])
                    .boxed(),
                ),
            ];
            variants.push((
                3,
                Just(vec![
                    Op::Allocate(Request {
                        linear: false,
                        ..big
                    }),
                    Op::Allocate(small),
                ])
                .boxed(),
            ));
            let shared = world.shared_block_size(memory_type);
            if shared / 4 + 1 < shared / 2
                && sizes_asked_for_a_new_block(&world, memory_type, shared / 2 - 1) == 3
            {
                variants.push((
                    3,
                    (shared / 4 + 1..shared / 2, any::<bool>())
                        .prop_map(move |(size, linear)| {
                            vec![
                                Op::FreeEmptyBlocks,
                                Op::FailNextAllocation(out_of_device_memory),
                                Op::FailNextAllocation(out_of_device_memory),
                                Op::Allocate(Request::plain(size, 1, memory_type)),
                                Op::Allocate(Request { linear, ..small }),
                            ]
                        })
                        .boxed(),
                ));
            }
            if out_of_memory_after.len() > 1 {
                variants.push((
                    2,
                    any::<bool>()
                        .prop_map(move |mapped| {
                            let mut ops = vec![
                                Op::FailNextAllocation(out_of_device_memory);
                                every_type_out_of_memory
                            ];
                            ops.push(Op::Allocate(Request {
                                mapped,
                                ..any_memory_type
                            }));
                            ops
                        })
                        .boxed(),
                ));
            }
            if !fallbacks_that_change_host_visibility.is_empty() {
                variants.push((
                    4,
                    prop::sample::select(fallbacks_that_change_host_visibility.clone())
                        .prop_map(move |(first, then, asked)| {
                            let mut ops = vec![Op::FailNextAllocation(out_of_device_memory); asked];
                            ops.push(Op::Allocate(Request {
                                memory_type_bits: 1 << first | 1 << then,
                                mapped: true,
                                ..Request::plain(1, 1, first)
                            }));
                            ops
                        })
                        .boxed(),
                ));
            }
            let asked = sizes_asked_for_a_new_block(&world, memory_type, 1);
            if asked > 1 {
                variants.push((
                    4,
                    (
                        1..asked,
                        prop::sample::select(OTHER_ALLOCATION_FAILURES.to_vec()),
                        prop_oneof![1 => 1..asked, 2 => Just(asked - 1)],
                    )
                        .prop_map(move |(failing, other_failure, failures)| {
                            let mut ops =
                                vec![Op::FailNextAllocation(out_of_device_memory); failing];
                            ops.extend([
                                Op::FailNextAllocation(other_failure),
                                Op::Allocate(small),
                                Op::FreeAll,
                            ]);
                            ops.extend(vec![
                                Op::FailNextAllocation(out_of_device_memory);
                                failures
                            ]);
                            ops.push(Op::Allocate(small));
                            ops
                        })
                        .boxed(),
                ));
            }
            if !heap_limited.is_empty() {
                variants.push((
                    2,
                    (prop::sample::select(heap_limited.clone()), 1..=2u64)
                        .prop_map(move |((memory_type, heap_size), times)| {
                            let larger = Request::plain(heap_size * times + 1, 1, memory_type);
                            vec![
                                Op::Allocate(Request {
                                    alignment: 3,
                                    ..larger
                                }),
                                Op::Allocate(Request {
                                    device_mask: true,
                                    ..larger
                                }),
                                Op::Allocate(Request {
                                    memory_type_bits: u32::MAX,
                                    ..larger
                                }),
                            ]
                        })
                        .boxed(),
                ));
            }
            prop::collection::vec(Union::new_weighted(variants), 2..=5)
                .prop_map(|variants| variants.join(&Op::FreeAll))
        })
        .boxed()
}

impl Aim {
    fn memory_types(self, world: &World) -> Vec<u32> {
        match self {
            Aim::FailingSynchronizations => memory_types_where(world, |memory_type| {
                has_room(world, memory_type)
                    && memory_type.flags.contains(VISIBLE)
                    && !memory_type.flags.contains(COHERENT)
            }),
            Aim::FaultyMaps
            | Aim::MappingOperationsInEveryState
            | Aim::MappingsThatShareABlock
            | Aim::MappedAllocationsWhoseMappingFails => memory_types_where(world, |memory_type| {
                has_room(world, memory_type) && memory_type.flags.contains(VISIBLE)
            }),
            Aim::StaleAndForeignHandles | Aim::BlocksAndFailedAllocations => {
                memory_types_where(world, |memory_type| has_room(world, memory_type))
            }
        }
    }

    fn episodes(self, world: &World) -> Option<BoxedStrategy<Vec<Op>>> {
        let memory_types = self.memory_types(world);
        if memory_types.is_empty() {
            return None;
        }
        Some(match self {
            Aim::FailingSynchronizations => failing_synchronizations(memory_types),
            Aim::FaultyMaps => faulty_maps(memory_types),
            Aim::MappingOperationsInEveryState => mapping_operations_in_every_state(memory_types),
            Aim::MappingsThatShareABlock => mappings_that_share_a_block(memory_types),
            Aim::StaleAndForeignHandles => stale_and_foreign_handles(memory_types),
            Aim::BlocksAndFailedAllocations => blocks_and_failed_allocations(world, memory_types),
            Aim::MappedAllocationsWhoseMappingFails => {
                mapped_allocations_whose_mapping_fails(memory_types)
            }
        })
    }
}

pub fn aimed_scenarios(aims: &[Aim]) -> impl Strategy<Value = Scenario> + use<> {
    let aims = aims.to_vec();
    let applicable = aims.clone();
    worlds()
        .prop_filter("no aim applies to the world", move |world| {
            applicable
                .iter()
                .any(|aim| !aim.memory_types(world).is_empty())
        })
        .prop_flat_map(move |world| {
            let episodes = Union::new(aims.iter().filter_map(|aim| aim.episodes(&world)));
            (prop::collection::vec(episodes, 2..=5), mixes(), Just(world))
        })
        .prop_flat_map(|(episodes, mix, world)| {
            prop::collection::vec(ops(&world, mix), 0..=16).prop_map(move |tail| {
                let mut ops = Vec::new();
                for episode in &episodes {
                    ops.extend_from_slice(episode);
                    ops.push(Op::FreeAll);
                }
                ops.extend(tail);
                Scenario {
                    world: world.clone(),
                    mix,
                    ops,
                }
            })
        })
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Coverage {
    pub events: BTreeMap<String, u64>,
    pub pairs: BTreeSet<(String, String)>,
    last: Option<String>,
}

impl Coverage {
    fn step(&mut self, outcome: impl Into<String>) {
        let outcome = outcome.into();
        *self.events.entry(outcome.clone()).or_default() += 1;
        if let Some(last) = self.last.replace(outcome.clone()) {
            self.pairs.insert((last, outcome));
        }
    }

    fn note(&mut self, event: impl Into<String>) {
        *self.events.entry(event.into()).or_default() += 1;
    }

    pub fn merge(&mut self, other: &Coverage) {
        for (event, count) in &other.events {
            *self.events.entry(event.clone()).or_default() += count;
        }
        self.pairs.extend(other.pairs.iter().cloned());
    }

    pub fn count(&self, event: &str) -> u64 {
        self.events.get(event).copied().unwrap_or(0)
    }
}

struct Live {
    allocation: Allocation,
    twin: Option<Allocation>,
    twin_persistent: Option<NonNull<u8>>,
    requested_size: u64,
    alignment: u64,
    name: Option<String>,
    raw_mappings: usize,
    persistent: Option<NonNull<u8>>,
    allocation_id: u64,
    fill: Option<u8>,
    zero_initialized: bool,
}

impl Live {
    fn memory(&self) -> u64 {
        self.allocation.memory().0
    }

    fn range(&self) -> (u64, u64) {
        (self.allocation.offset(), self.allocation.size())
    }

    fn mapping_references(&self) -> usize {
        self.raw_mappings + usize::from(self.persistent.is_some())
    }

    fn mapping_state(&self) -> &'static str {
        match (self.raw_mappings, self.persistent.is_some()) {
            (0, false) => "unmapped",
            (0, true) => "persistent",
            (1, false) => "raw",
            (_, false) => "raw twice or more",
            (_, true) => "raw and persistent",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Block {
    size: u64,
    memory_type: u32,
    linear: bool,
    allocate_flags: vk::MemoryAllocateFlags,
    requested_flags: vk::MemoryAllocateFlags,
    own: bool,
    made_for_one_request: bool,
    block_index: usize,
}

struct Observation {
    snapshot: AllocatorSnapshot,
    memory_objects: HashMap<vk::DeviceMemory, MemoryObject>,
    calls: Calls,
    synchronized: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum MapExpectation {
    NotHostVisible,
    Fails(vk::VkResult),
    ReturnsNull,
    MapsTheBlock,
    SharesTheMapping,
}

pub struct Harness {
    allocator: Allocator,
    twin: Allocator,
    fake: FakeDevice,
    twin_fake: FakeDevice,
    world: World,
    live: Vec<Live>,
    stale: Vec<(Allocation, Option<NonNull<u8>>)>,
    blocks: BTreeMap<u64, Block>,
    allocation_fails: VecDeque<vk::VkResult>,
    map_fault: Option<MapFault>,
    synchronization_fails: Option<vk::VkResult>,
    seen_allocation_ids: BTreeSet<u64>,
    made: u64,
    pub coverage: Coverage,
}

const OTHER_ALLOCATION_FAILURES: [vk::VkResult; 4] = [
    vk::VkResult::ERROR_OUT_OF_HOST_MEMORY,
    vk::VkResult::ERROR_TOO_MANY_OBJECTS,
    vk::VkResult::ERROR_INVALID_EXTERNAL_HANDLE,
    vk::VkResult::ERROR_INVALID_OPAQUE_CAPTURE_ADDRESS,
];
const MAP_FAILURES: [vk::VkResult; 3] = [
    vk::VkResult::ERROR_MEMORY_MAP_FAILED,
    vk::VkResult::ERROR_OUT_OF_DEVICE_MEMORY,
    vk::VkResult::ERROR_OUT_OF_HOST_MEMORY,
];
const MEMORY_OF_AN_UNDONE_ALLOCATION: u64 = u64::MAX;

const SYNCHRONIZATION_FAILURES: [vk::VkResult; 2] = [
    vk::VkResult::ERROR_OUT_OF_DEVICE_MEMORY,
    vk::VkResult::ERROR_OUT_OF_HOST_MEMORY,
];

fn gaps(size: u64, taken: &[(u64, u64)]) -> Vec<(u64, u64)> {
    let mut taken = taken.to_vec();
    taken.sort_unstable();
    let mut gaps = Vec::new();
    let mut end = 0;
    for (offset, length) in taken {
        if offset > end {
            gaps.push((end, offset - end));
        }
        end = offset + length;
    }
    if size > end {
        gaps.push((end, size - end));
    }
    gaps
}

fn fits(gap: (u64, u64), size: u64, alignment: u64) -> bool {
    let (start, length) = gap;
    let padding = (alignment - start % alignment) % alignment;
    padding
        .checked_add(size)
        .is_some_and(|needed| needed <= length)
}

impl Harness {
    pub fn new(world: &World) -> Self {
        let fake = FakeDevice::with_non_coherent_atom_size(world.non_coherent_atom_size);
        let twin_fake = FakeDevice::with_non_coherent_atom_size(world.non_coherent_atom_size);
        let allocator = |fake: &FakeDevice| {
            Allocator::new(AllocatorCreateDesc {
                device: fake.device(),
                memory_properties: world.memory_properties(),
                non_coherent_atom_size: world.non_coherent_atom_size,
                block_size: world.block_size,
                memory_allocate_flags: world.allocator_flags,
            })
        };
        Self {
            allocator: allocator(&fake),
            twin: allocator(&twin_fake),
            fake,
            twin_fake,
            world: world.clone(),
            live: Vec::new(),
            stale: Vec::new(),
            blocks: BTreeMap::new(),
            allocation_fails: VecDeque::new(),
            map_fault: None,
            synchronization_fails: None,
            seen_allocation_ids: BTreeSet::new(),
            made: 0,
            coverage: Coverage::default(),
        }
    }

    pub fn run(scenario: &Scenario) -> Result<Coverage, String> {
        let mut harness = Harness::new(&scenario.world);
        for (step, op) in scenario.ops.iter().enumerate() {
            harness
                .apply(op)
                .map_err(|problem| format!("step {step}, {op:?}: {problem}"))?;
        }
        harness
            .finish()
            .map_err(|problem| format!("after the last step: {problem}"))
    }

    pub fn apply(&mut self, op: &Op) -> Checked {
        match *op {
            Op::Allocate(request) => self.allocate(&request)?,
            Op::Free(pick) => self.free(pick)?,
            Op::MapMemory(pick) => self.map_memory(pick)?,
            Op::UnmapMemory(pick) => self.unmap_memory(pick)?,
            Op::MapPersistent(pick) => self.map_persistent(pick)?,
            Op::Guard(pick, guard_use) => self.guard(pick, guard_use)?,
            Op::Flush(pick) => self.synchronize(pick, Synchronization::Flush)?,
            Op::Invalidate(pick) => self.synchronize(pick, Synchronization::Invalidate)?,
            Op::FlushRange(pick, span) => {
                self.synchronize_range(pick, Synchronization::Flush, span)?
            }
            Op::InvalidateRange(pick, span) => {
                self.synchronize_range(pick, Synchronization::Invalidate, span)?
            }
            Op::FreeAll => self.free_all()?,
            Op::FreeEmptyBlocks => self.free_empty_blocks()?,
            Op::UseStale(pick, handle_use) => self.use_stale(pick, handle_use)?,
            Op::UseForeign(pick, handle_use) => self.use_foreign(pick, handle_use)?,
            Op::FailNextAllocation(failure) => {
                self.allocation_fails.push_back(failure);
                self.fake.script_allocations([failure]);
                self.coverage.step("arm a failing vkAllocateMemory");
            }
            Op::FaultNextMap(fault) => {
                self.map_fault = Some(fault);
                self.fake.fault_next_map(fault);
                self.coverage.step("arm a faulty vkMapMemory");
            }
            Op::FailNextSynchronization(failure) => {
                self.synchronization_fails = Some(failure);
                self.fake.fail_next_synchronization(failure);
                self.coverage.step("arm a failing flush or invalidate");
            }
        }
        self.check()
    }

    pub fn finish(mut self) -> Result<Coverage, String> {
        unsafe {
            for index in (0..self.live.len()).rev() {
                let mut live = self.live.remove(index);
                while live.raw_mappings > 0 {
                    self.allocator
                        .unmap_memory(&live.allocation)
                        .map_err(|error| format!("unmapping at the end: {error:?}"))?;
                    live.raw_mappings -= 1;
                }
                let memory = live.memory();
                self.allocator
                    .free(live.allocation)
                    .map_err(|error| format!("freeing at the end: {error:?}"))?;
                if self.taken_in(memory).is_empty()
                    && let Some(freed) = self.block_freed_when_emptied(memory)
                {
                    self.blocks.remove(&freed);
                }
                if let Some(twin) = live.twin {
                    self.twin
                        .free(twin)
                        .map_err(|error| format!("freeing the twin at the end: {error:?}"))?;
                }
                self.check()?;
            }
        }
        ensure!(self.allocator.is_empty(), "the allocator is not empty");
        ensure!(self.twin.is_empty(), "the twin allocator is not empty");
        let blocks = self.blocks.len();
        let before = self.fake.calls();
        let Harness {
            allocator,
            twin,
            fake,
            twin_fake,
            mut coverage,
            ..
        } = self;
        drop(allocator);
        drop(twin);
        let calls = fake.calls();
        ensure_eq!(
            calls.free - before.free,
            blocks,
            "vkFreeMemory calls of dropping the allocator"
        );
        ensure_eq!(
            (calls.allocate, calls.map, calls.unmap),
            (before.allocate, before.map, before.unmap),
            "other calls of dropping the allocator"
        );
        if blocks > 0 {
            coverage.note("drop: frees the blocks");
        }
        ensure_eq!(
            fake.memory_objects(),
            HashMap::new(),
            "memory left on the device"
        );
        ensure_eq!(
            twin_fake.memory_objects(),
            HashMap::new(),
            "memory left on the twin device"
        );
        ensure_eq!(
            (fake.misuse(), twin_fake.misuse()),
            (Vec::<String>::new(), Vec::<String>::new()),
            "invalid calls to the devices while dropping the allocators"
        );
        ensure!(
            calls.allocate >= calls.free,
            "more vkFreeMemory than vkAllocateMemory calls: {calls:?}"
        );
        Ok(coverage)
    }

    fn pick_live(&self, pick: Pick, fitting: impl Fn(&Live) -> bool) -> Option<usize> {
        if !pick.any {
            let fitting = (0..self.live.len())
                .filter(|&index| fitting(&self.live[index]))
                .collect::<Vec<_>>();
            if let Some(chosen) = pick.among(fitting.len()) {
                return Some(fitting[chosen]);
            }
        }
        pick.among(self.live.len())
    }

    fn is_host_visible(&self, live: &Live) -> bool {
        self.flags_of(live.allocation.memory_type_index())
            .contains(VISIBLE)
    }

    fn is_coherent(&self, live: &Live) -> bool {
        self.flags_of(live.allocation.memory_type_index())
            .contains(COHERENT)
    }

    fn shares_its_block(&self, live: &Live) -> bool {
        self.live
            .iter()
            .filter(|other| other.memory() == live.memory())
            .count()
            > 1
    }

    fn observe(&self) -> Observation {
        Observation {
            snapshot: self.allocator.snapshot(),
            memory_objects: self.fake.memory_objects(),
            calls: self.fake.calls(),
            synchronized: self.fake.synchronized().len(),
        }
    }

    fn state_is_as(&self, before: &Observation, what: &str) -> Checked {
        ensure_eq!(
            self.allocator.snapshot(),
            before.snapshot,
            "{what} changed the allocator"
        );
        ensure_eq!(
            self.fake.memory_objects(),
            before.memory_objects,
            "{what} changed the memory of the device"
        );
        Ok(())
    }

    fn nothing_happened_since(&self, before: &Observation, what: &str) -> Checked {
        self.state_is_as(before, what)?;
        ensure_eq!(self.fake.calls(), before.calls, "{what} called the device");
        ensure_eq!(
            self.fake.synchronized().len(),
            before.synchronized,
            "{what} flushed or invalidated"
        );
        Ok(())
    }

    fn flags_of(&self, memory_type: u32) -> vk::MemoryPropertyFlags {
        self.world.memory_types[memory_type as usize].flags
    }

    fn taken_in(&self, memory: u64) -> Vec<(u64, u64)> {
        self.live
            .iter()
            .filter(|live| live.memory() == memory)
            .map(Live::range)
            .collect()
    }

    fn block_freed_when_emptied(&self, memory: u64) -> Option<u64> {
        let block = self.blocks[&memory];
        if block.own || block.size > self.world.shared_block_size(block.memory_type) {
            return Some(memory);
        }
        let (&other, other_block) = self.blocks.iter().find(|&(&other, other_block)| {
            other != memory
                && other_block.memory_type == block.memory_type
                && other_block.allocate_flags == block.allocate_flags
                && self.taken_in(other).is_empty()
        })?;
        Some(if block.size > other_block.size {
            other
        } else {
            memory
        })
    }

    fn mapping_references_in(&self, memory: u64) -> usize {
        self.live
            .iter()
            .filter(|live| live.memory() == memory)
            .map(Live::mapping_references)
            .sum()
    }

    fn flags_of_the_allocation(&self, request: &Request) -> vk::MemoryAllocateFlags {
        request.allocate_flags() | self.world.allocator_flags
    }

    fn has_memory_of_its_own(&self, request: &Request) -> bool {
        request.needs_its_own_memory()
            || self
                .flags_of_the_allocation(request)
                .contains(vk::MemoryAllocateFlags::ZERO_INITIALIZE_EXT)
    }

    fn effective_alignment(&self, memory_type: u32, alignment: u64) -> u64 {
        let flags = self.flags_of(memory_type);
        if flags.contains(VISIBLE) && !flags.contains(COHERENT) {
            alignment.max(1).max(self.world.atom())
        } else {
            alignment.max(1)
        }
    }

    fn failed_allocation(
        &mut self,
        before: &Observation,
        request: &Request,
        name: Option<&str>,
        resource: u64,
        (allocate_calls, freed, consumed): (usize, &[u64], &[vk::VkResult]),
        error: AllocationError,
    ) -> Checked {
        let calls = self.fake.calls();
        ensure_eq!(
            (calls.allocate, calls.free),
            (
                before.calls.allocate + allocate_calls,
                before.calls.free + freed.len()
            ),
            "vkAllocateMemory and vkFreeMemory calls of a failed allocation that frees the empty \
             blocks {freed:?}"
        );
        if freed.is_empty() {
            return self.state_is_as(before, "a failed allocation");
        }
        self.twin_fake.script_allocations(consumed.iter().copied());
        let twin = unsafe { self.twin.allocate(create_desc(request, name, resource)) };
        ensure_eq!(
            twin.map(|_| ()),
            Err(error),
            "the twin allocator given the same request and the same failures"
        );
        Ok(())
    }

    fn allocate(&mut self, request: &Request) -> Checked {
        self.made += 1;
        let resource = 1000 + self.made;
        let name = request.named.then(|| format!("allocation {}", self.made));
        let before = self.observe();
        let result = unsafe {
            self.allocator
                .allocate(create_desc(request, name.as_deref(), resource))
        };

        let allocate_flags = self.flags_of_the_allocation(request);
        let added_flags = allocate_flags != request.allocate_flags();
        let invalid = if request.size == 0 {
            Some("0 bytes")
        } else if request.alignment != 0 && !request.alignment.is_power_of_two() {
            Some("alignment that is not a power of two")
        } else if allocate_flags.contains(vk::MemoryAllocateFlags::DEVICE_MASK) {
            Some("DEVICE_MASK")
        } else {
            None
        };
        if let Some(invalid) = invalid {
            if invalid == "DEVICE_MASK" && !request.device_mask {
                self.coverage
                    .note("allocate: refused for DEVICE_MASK that the allocator adds");
            }
            ensure_eq!(
                result,
                Err(AllocationError::InvalidAllocationCreateDesc),
                "a description with {invalid}"
            );
            self.coverage
                .step(format!("allocate: invalid description: {invalid}"));
            match documented_memory_type(&self.world, request) {
                None => self
                    .coverage
                    .note("invalid description without a compatible memory type"),
                Some(memory_type)
                    if self
                        .world
                        .known_heap_size(memory_type)
                        .is_some_and(|heap_size| request.size > heap_size) =>
                {
                    self.coverage
                        .note("invalid description larger than the memory heap")
                }
                Some(_) => {}
            }
            return self.nothing_happened_since(&before, "an invalid description");
        }
        let zero_initialized =
            allocate_flags.contains(vk::MemoryAllocateFlags::ZERO_INITIALIZE_EXT);
        let own = self.has_memory_of_its_own(request);
        let mut left_out = Vec::new();
        let mut reasons = Vec::new();
        let mut consumed = Vec::new();
        let mut freed = Vec::new();
        let mut allocate_calls = 0;
        let (memory_type, alignment, holding, empty, block_size, made_for_one_request) = loop {
            let Some(memory_type) = documented_memory_type_without(&self.world, request, &left_out)
            else {
                if left_out.is_empty() {
                    ensure_eq!(
                        result,
                        Err(AllocationError::NoCompatibleMemoryType),
                        "no memory type is allowed and suitable"
                    );
                    self.coverage.step("allocate: no compatible memory type");
                    return self.nothing_happened_since(&before, "a refused allocation");
                }
                ensure_eq!(
                    result,
                    Err(AllocationError::OutOfMemory),
                    "the result when the memory types {left_out:?} are out of memory: {reasons:?}"
                );
                self.coverage.step(match reasons[..] {
                    ["larger than the memory heap"] => "allocate: larger than the memory heap",
                    ["vkAllocateMemory is out of memory"] => {
                        "allocate: the device is out of memory"
                    }
                    _ => "allocate: every memory type is out of memory",
                });
                return self.failed_allocation(
                    &before,
                    request,
                    name.as_deref(),
                    resource,
                    (allocate_calls, &freed, &consumed),
                    AllocationError::OutOfMemory,
                );
            };
            if self
                .world
                .known_heap_size(memory_type)
                .is_some_and(|heap_size| request.size > heap_size)
            {
                left_out.push(memory_type);
                reasons.push("larger than the memory heap");
                continue;
            }
            let alignment = self.effective_alignment(memory_type, request.alignment);
            let first_with_room = |empty: bool| {
                self.blocks
                    .iter()
                    .filter(|&(&memory, block)| {
                        !own && !block.own
                            && block.memory_type == memory_type
                            && block.allocate_flags == allocate_flags
                            && self.taken_in(memory).is_empty() == empty
                            && (empty || block.linear == request.linear)
                            && gaps(block.size, &self.taken_in(memory))
                                .into_iter()
                                .any(|gap| fits(gap, request.size, alignment))
                    })
                    .min_by_key(|(_, block)| block.block_index)
                    .map(|(&memory, _)| memory)
            };
            let holding = first_with_room(false);
            let empty = first_with_room(true);
            if holding.is_some() || empty.is_some() {
                break (memory_type, alignment, holding, empty, 0, false);
            }
            let shared = self.world.shared_block_size(memory_type);
            let largest_of = |counted: &dyn Fn(&Block) -> bool| {
                self.blocks
                    .values()
                    .filter(|block| {
                        block.memory_type == memory_type && !block.own && counted(block)
                    })
                    .map(|block| block.size)
                    .max()
                    .unwrap_or(0)
            };
            let largest_block = largest_of(&|block| !block.made_for_one_request);
            let first_size = if own {
                request.size
            } else {
                self.world
                    .new_shared_block_size(memory_type, request.size, largest_block)
            };
            let mut made_for_one_request = own || request.size > shared / 2;
            for (also_counted, event) in [
                (
                    &(|block: &Block| block.size > shared / 2) as &dyn Fn(&Block) -> bool,
                    "allocate: a block made for one large request does not make the next block \
                     larger",
                ),
                (
                    &|block: &Block| block.size <= shared / 2,
                    "allocate: a block of the size of a request made when the heap is full does \
                     not make the next block larger",
                ),
            ] {
                let counting_it =
                    largest_of(&|block| !block.made_for_one_request || also_counted(block));
                if !own
                    && first_size
                        != self
                            .world
                            .new_shared_block_size(memory_type, request.size, counting_it)
                {
                    self.coverage.note(event);
                }
            }
            if !own && request.size > shared / 2 && request.size <= shared {
                self.coverage.note(
                    "allocate: a request larger than half the block size gets a block of its own \
                     size",
                );
            } else if !own && largest_block == 0 && first_size == shared / 8 {
                self.coverage.note(
                    "allocate: the first block of a memory type is an eighth of the block size",
                );
            } else if !own && first_size > shared / 8 && first_size < shared {
                self.coverage
                    .note("allocate: the new block is smaller than the block size and larger than the largest");
            }
            let mut block_size = first_size;
            allocate_calls += 1;
            let mut failure = self.allocation_fails.pop_front();
            consumed.extend(failure);
            let heap = self.world.memory_types[memory_type as usize].heap;
            let empty_in_heap = self
                .blocks
                .iter()
                .filter(|&(&memory, block)| {
                    self.world.memory_types[block.memory_type as usize].heap == heap
                        && self.taken_in(memory).is_empty()
                })
                .map(|(&memory, _)| memory)
                .collect::<Vec<_>>();
            if failure == Some(vk::VkResult::ERROR_OUT_OF_DEVICE_MEMORY)
                && !empty_in_heap.is_empty()
            {
                for memory in &empty_in_heap {
                    self.blocks.remove(memory);
                }
                freed.extend(empty_in_heap);
                allocate_calls += 1;
                failure = self.allocation_fails.pop_front();
                consumed.extend(failure);
                self.coverage
                    .note("allocate: frees the empty blocks of the heap and retries");
                self.coverage.note(match failure {
                    None => "allocate: the retry after freeing the empty blocks succeeds",
                    Some(_) => "allocate: the retry after freeing the empty blocks fails",
                });
            }
            let halves = [first_size / 2, first_size / 4, first_size / 8];
            if failure == Some(vk::VkResult::ERROR_OUT_OF_DEVICE_MEMORY) && !own {
                for (step, smaller) in halves.into_iter().chain([request.size]).enumerate() {
                    if failure == Some(vk::VkResult::ERROR_OUT_OF_DEVICE_MEMORY)
                        && smaller >= request.size
                        && smaller < block_size
                    {
                        block_size = smaller;
                        made_for_one_request = step == halves.len();
                        allocate_calls += 1;
                        failure = self.allocation_fails.pop_front();
                        consumed.extend(failure);
                    }
                }
                if block_size < first_size {
                    self.coverage.note(match failure {
                        None if halves.contains(&block_size) => {
                            "allocate: a smaller block succeeds after the block size fails"
                        }
                        None => "allocate: a block of the size of the request succeeds",
                        Some(vk::VkResult::ERROR_OUT_OF_DEVICE_MEMORY) => {
                            "allocate: every smaller block is out of memory too"
                        }
                        Some(_) => "allocate: a smaller block fails with another Vulkan error",
                    });
                }
            }
            match failure {
                None => {
                    break (
                        memory_type,
                        alignment,
                        None,
                        None,
                        block_size,
                        made_for_one_request,
                    );
                }
                Some(vk::VkResult::ERROR_OUT_OF_DEVICE_MEMORY) => {
                    left_out.push(memory_type);
                    reasons.push("vkAllocateMemory is out of memory");
                }
                Some(failure) => {
                    ensure_eq!(
                        result,
                        Err(AllocationError::Vulkan(failure)),
                        "the result when vkAllocateMemory fails with {failure:?}"
                    );
                    self.coverage.step("allocate: another Vulkan error");
                    return self.failed_allocation(
                        &before,
                        request,
                        name.as_deref(),
                        resource,
                        (allocate_calls, &freed, &consumed),
                        AllocationError::Vulkan(failure),
                    );
                }
            }
        };
        if !left_out.is_empty() {
            self.coverage
                .note("allocate: falls back to another memory type");
        }
        for reason in &reasons {
            self.coverage.note(match *reason {
                "larger than the memory heap" => {
                    "allocate: falls back past a heap that is too small"
                }
                _ => "allocate: falls back past a memory type that is out of memory",
            });
        }

        let chosen = holding.or(empty);
        let maps = request.mapped && self.flags_of(memory_type).contains(VISIBLE);
        if !left_out.is_empty() && maps {
            self.coverage
                .note("allocate: mapped after falling back to another memory type");
        } else if !left_out.is_empty() && request.mapped {
            self.coverage.note(
                "allocate: mapped is ignored after falling back to memory that is not host-visible",
            );
        }
        let map_expectation = if !maps {
            None
        } else if chosen.is_some_and(|memory| self.mapping_references_in(memory) > 0) {
            Some(MapExpectation::SharesTheMapping)
        } else {
            Some(self.fault_of_the_next_map())
        };
        if let Some(expectation @ (MapExpectation::Fails(_) | MapExpectation::ReturnsNull)) =
            map_expectation
        {
            return self.check_undone_allocation(
                request,
                resource,
                (memory_type, chosen, block_size, made_for_one_request),
                (expectation, result),
                &before,
                (allocate_calls, &freed, &consumed),
            );
        }

        let calls = self.fake.calls();
        ensure_eq!(
            (calls.allocate, calls.free),
            (
                before.calls.allocate + allocate_calls,
                before.calls.free + freed.len()
            ),
            "vkAllocateMemory and vkFreeMemory calls of an allocation that falls back past \
             {left_out:?} and frees the empty blocks {freed:?}"
        );
        let allocation = if let Some(chosen) = chosen {
            let allocation =
                result.map_err(|error| format!("a shared block has room, but: {error:?}"))?;
            let memory = allocation.memory().0;
            ensure_eq!(
                memory,
                chosen,
                "the block of the allocation, which is the first block with room that holds \
                 allocations of its kind, or else the first empty block with room"
            );
            if holding.is_some() && empty.is_some() {
                self.coverage
                    .note("allocate: tries the empty block after the blocks that hold allocations");
            }
            if self.blocks[&memory].requested_flags != request.allocate_flags() {
                self.coverage.note(
                    "allocate: shares a block with a request that named other flags, which the \
                     allocator adds",
                );
            }
            if holding.is_none()
                && let Some(block) = self.blocks.get_mut(&memory)
            {
                self.coverage.note(if block.linear == request.linear {
                    "allocate: reuses the empty block"
                } else {
                    "allocate: reuses the empty block for the other kind of resource"
                });
                block.linear = request.linear;
            }
            self.coverage.step("allocate: into a shared block");
            allocation
        } else {
            let allocation =
                result.map_err(|error| format!("new memory was allocated, but: {error:?}"))?;
            let memory = allocation.memory();
            ensure!(
                !before.memory_objects.contains_key(&memory) || freed.contains(&memory.0),
                "new memory has the handle of existing memory {memory:?}"
            );
            ensure_eq!(
                self.fake.memory_objects().get(&memory),
                Some(&MemoryObject {
                    size: block_size,
                    memory_type_index: memory_type,
                    mapped: maps,
                }),
                "the new memory object"
            );
            let chain = Chain {
                flags: (!allocate_flags.is_empty()).then_some((allocate_flags, 0)),
                dedicated: match request.scheme {
                    Scheme::Managed => None,
                    Scheme::DedicatedBuffer => Some(Dedicated::Buffer(vk::Buffer(resource))),
                    Scheme::DedicatedImage => Some(Dedicated::Image(vk::Image(resource))),
                },
                export: request.export.then_some(request.export_handle_types()),
            };
            ensure_eq!(
                self.fake.chains().get(&memory),
                Some(&chain),
                "the pNext chain of vkAllocateMemory"
            );
            let block_index = self.block_index_of(memory)?;
            self.blocks.insert(
                memory.0,
                Block {
                    size: block_size,
                    memory_type,
                    linear: request.linear,
                    allocate_flags,
                    requested_flags: request.allocate_flags(),
                    own,
                    made_for_one_request,
                    block_index,
                },
            );
            if zero_initialized {
                self.coverage.note("allocation of zero-initialized memory");
            }
            if added_flags {
                self.coverage
                    .note("allocate: new memory with flags that the allocator adds");
                if !request.needs_its_own_memory() && own {
                    self.coverage.note(
                        "allocate: memory of its own for ZERO_INITIALIZE_EXT that the allocator \
                         adds",
                    );
                }
            }
            if !own && self.world.shared_block_size(memory_type) < self.world.block_size.max(1) {
                self.coverage
                    .note("shared block limited by an eighth of its memory heap");
            }
            self.coverage.step(if own {
                "allocate: memory of its own"
            } else if request.size > self.world.shared_block_size(memory_type) {
                "allocate: a new block of the size of the allocation"
            } else {
                "allocate: a new shared block"
            });
            allocation
        };

        let calls = self.fake.calls();
        ensure_eq!(
            (
                calls.map - before.calls.map,
                calls.unmap - before.calls.unmap
            ),
            (
                usize::from(map_expectation == Some(MapExpectation::MapsTheBlock)),
                0
            ),
            "vkMapMemory and vkUnmapMemory calls of an allocation made with mapped {} in memory \
             that is {}host-visible, expecting {map_expectation:?}",
            request.mapped,
            if self.flags_of(memory_type).contains(VISIBLE) {
                ""
            } else {
                "not "
            }
        );
        ensure_eq!(
            allocation.memory_type_index(),
            memory_type,
            "the memory type of the allocation"
        );
        ensure_eq!(
            allocation.memory_properties(),
            self.flags_of(memory_type),
            "memory_properties() of the allocation"
        );
        ensure_eq!(
            allocation.is_dedicated(),
            own,
            "is_dedicated() of the allocation"
        );
        let memory = allocation.memory().0;
        let block = self.blocks[&memory];
        let (offset, size) = (allocation.offset(), allocation.size());
        ensure!(
            offset % alignment == 0,
            "offset {offset} is not a multiple of {alignment}"
        );
        let gap = gaps(block.size, &self.taken_in(memory))
            .into_iter()
            .find(|&(start, length)| {
                start <= offset
                    && offset
                        .checked_add(size)
                        .is_some_and(|end| end <= start + length)
            });
        let Some((start, length)) = gap else {
            return Err(format!(
                "{size} bytes at {offset} are not inside one free range of the block"
            ));
        };
        ensure!(
            offset - start < alignment,
            "{} bytes are skipped before offset {offset}, more than alignment {alignment} needs",
            offset - start
        );
        ensure!(
            size >= request.size,
            "{size} bytes were given for a request of {} bytes",
            request.size
        );
        let remainder = start + length - offset - request.size;
        if own {
            ensure_eq!(
                (offset, size),
                (0, request.size),
                "the range of an allocation with memory of its own"
            );
        } else if remainder < SMALLEST_REMAINDER_KEPT_FREE {
            ensure_eq!(
                size,
                request.size + remainder,
                "the size when {remainder} bytes remain after the allocation"
            );
            if remainder > 0 {
                self.coverage.note("allocation takes a small remainder");
            }
        } else {
            ensure_eq!(
                size,
                request.size,
                "the size when {remainder} bytes remain after the allocation"
            );
        }
        if offset > start {
            self.coverage.note("allocation after alignment padding");
        }
        if alignment > request.alignment.max(1) {
            self.coverage
                .note("allocation aligned to nonCoherentAtomSize");
        }

        let allocation_id = self.allocation_id_at(memory, offset)?;
        ensure!(
            self.seen_allocation_ids.insert(allocation_id),
            "allocation id {allocation_id} was used before"
        );

        let persistent = allocation.mapped_ptr();
        if maps {
            let base = self
                .fake
                .base_address(allocation.memory())
                .ok_or("the device has not mapped the memory of an allocation made with mapped")?;
            ensure_eq!(
                persistent.map(|pointer| pointer.as_ptr() as usize),
                Some(base + offset as usize),
                "mapped_ptr() of an allocation made with mapped in host-visible memory"
            );
            ensure_eq!(
                unsafe { allocation.mapped_slice() }.map(<[u8]>::len),
                Some(size as usize),
                "the length of mapped_slice() of an allocation made with mapped"
            );
            self.coverage.note(match map_expectation {
                Some(MapExpectation::SharesTheMapping) => {
                    "allocate: mapped at once in a block that is mapped"
                }
                _ => "allocate: mapped at once",
            });
        } else {
            ensure_eq!(
                persistent,
                None,
                "mapped_ptr() of an allocation made with mapped {} in memory that is {}host-visible",
                request.mapped,
                if self.flags_of(memory_type).contains(VISIBLE) {
                    ""
                } else {
                    "not "
                }
            );
            ensure!(
                unsafe { allocation.mapped_slice() }.is_none(),
                "an allocation that is not persistently mapped has a mapped slice"
            );
            if request.mapped {
                self.coverage
                    .note("allocate: mapped is ignored for memory that is not host-visible");
            }
        }

        self.twin_fake.script_allocations(consumed.iter().copied());
        let twin = unsafe {
            self.twin
                .allocate(create_desc(request, name.as_deref(), resource))
        }
        .map_err(|error| format!("the twin allocator refused the same request: {error:?}"))?;
        ensure_eq!(
            (
                twin.memory(),
                twin.offset(),
                twin.size(),
                twin.memory_type_index()
            ),
            (
                allocation.memory(),
                offset,
                size,
                allocation.memory_type_index()
            ),
            "an allocator given the same requests placed this one elsewhere"
        );
        let twin_persistent = twin.mapped_ptr();
        ensure_eq!(
            twin_persistent.map(|pointer| pointer.as_ptr() as usize),
            if maps {
                self.twin_fake
                    .base_address(twin.memory())
                    .map(|base| base + offset as usize)
            } else {
                None
            },
            "mapped_ptr() of the allocation of the twin allocator"
        );

        self.live.push(Live {
            allocation,
            twin: Some(twin),
            twin_persistent,
            requested_size: request.size,
            alignment,
            name,
            raw_mappings: 0,
            persistent,
            allocation_id,
            fill: None,
            zero_initialized,
        });
        Ok(())
    }

    fn check_undone_allocation(
        &mut self,
        request: &Request,
        resource: u64,
        (memory_type, chosen, block_size, made_for_one_request): (u32, Option<u64>, u64, bool),
        (expectation, result): (MapExpectation, Result<Allocation, AllocationError>),
        before: &Observation,
        (allocate_calls, freed, consumed): (usize, &[u64], &[vk::VkResult]),
    ) -> Checked {
        let (expected, fault, unmaps, event) = match expectation {
            MapExpectation::Fails(failure) => (
                AllocationError::Vulkan(failure),
                MapFault::Fails(failure),
                0,
                "allocate: vkMapMemory fails and the allocation is undone",
            ),
            _ => (
                AllocationError::MappingFailed,
                MapFault::ReturnsNull,
                1,
                "allocate: vkMapMemory returns null and the allocation is undone",
            ),
        };
        ensure_eq!(
            result,
            Err(expected.clone()),
            "allocate with mapped when vkMapMemory gives {expectation:?}"
        );
        self.twin_fake.script_allocations(consumed.iter().copied());
        self.twin_fake.fault_next_map(fault);
        let twin_result = unsafe { self.twin.allocate(create_desc(request, None, resource)) };
        ensure_eq!(
            twin_result,
            Err(expected),
            "the twin allocator given the same request and the same fault of vkMapMemory"
        );
        let calls = self.fake.calls();
        ensure_eq!(
            (
                calls.map - before.calls.map,
                calls.unmap - before.calls.unmap
            ),
            (1, unmaps),
            "vkMapMemory and vkUnmapMemory calls of an allocation whose mapping gives \
             {expectation:?}"
        );
        self.coverage.note(event);
        let new_memory = self
            .fake
            .memory_objects()
            .into_iter()
            .filter(|(memory, _)| {
                !before.memory_objects.contains_key(memory) || freed.contains(&memory.0)
            })
            .collect::<Vec<_>>();
        if let Some(chosen) = chosen {
            ensure_eq!(
                (calls.allocate, calls.free, new_memory.len()),
                (
                    before.calls.allocate + allocate_calls,
                    before.calls.free + freed.len(),
                    0
                ),
                "vkAllocateMemory and vkFreeMemory calls and new memory of an allocation undone \
                 in an existing block, after freeing the empty blocks {freed:?}"
            );
            let block = self
                .blocks
                .get_mut(&chosen)
                .ok_or("the chosen block is not known")?;
            block.linear = request.linear;
            self.coverage
                .note("allocate: mapping fails in an existing block, which stays");
        } else {
            let own = self.has_memory_of_its_own(request);
            let block = Block {
                size: block_size,
                memory_type,
                linear: request.linear,
                allocate_flags: self.flags_of_the_allocation(request),
                requested_flags: request.allocate_flags(),
                own,
                made_for_one_request,
                block_index: 0,
            };
            self.blocks.insert(MEMORY_OF_AN_UNDONE_ALLOCATION, block);
            let freed_when_emptied = self.block_freed_when_emptied(MEMORY_OF_AN_UNDONE_ALLOCATION);
            self.blocks.remove(&MEMORY_OF_AN_UNDONE_ALLOCATION);
            let kept = freed_when_emptied != Some(MEMORY_OF_AN_UNDONE_ALLOCATION);
            if let Some(other) = freed_when_emptied.filter(|_| kept) {
                self.blocks.remove(&other);
                self.coverage
                    .note("allocate: mapping fails, and a smaller empty block is freed");
            }
            ensure_eq!(
                (
                    calls.allocate - before.calls.allocate,
                    calls.free - before.calls.free
                ),
                (
                    allocate_calls,
                    freed.len() + usize::from(freed_when_emptied.is_some())
                ),
                "vkAllocateMemory and vkFreeMemory calls of an allocation undone in a new block \
                 that is {}, after freeing the empty blocks {freed:?}",
                if kept { "kept" } else { "not kept" }
            );
            if kept {
                let [(memory, object)] = new_memory[..] else {
                    return Err(format!(
                        "an undone allocation whose new block is kept left the memory objects \
                         {new_memory:?}"
                    ));
                };
                ensure_eq!(
                    object,
                    MemoryObject {
                        size: block.size,
                        memory_type_index: memory_type,
                        mapped: false,
                    },
                    "the kept block of an undone allocation"
                );
                let block_index = self.block_index_of(memory)?;
                self.blocks.insert(
                    memory.0,
                    Block {
                        block_index,
                        ..block
                    },
                );
                self.coverage
                    .note("allocate: mapping fails, and the new block is kept empty");
            } else {
                ensure_eq!(
                    new_memory,
                    Vec::new(),
                    "the memory objects left by an undone allocation whose new block is freed"
                );
                self.coverage
                    .note("allocate: mapping fails, and the new block is freed");
            }
        }
        self.coverage
            .step("allocate: mapping fails and the allocation is undone");
        Ok(())
    }

    fn block_index_of(&self, memory: vk::DeviceMemory) -> Result<usize, String> {
        self.allocator
            .snapshot()
            .memory_types
            .iter()
            .flat_map(|memory_type| &memory_type.blocks)
            .find(|block| block.memory == memory)
            .map(|block| block.block_index)
            .ok_or_else(|| format!("the snapshot has no block for {memory:?}"))
    }

    fn allocation_id_at(&self, memory: u64, offset: u64) -> Result<u64, String> {
        self.allocator
            .snapshot()
            .memory_types
            .iter()
            .flat_map(|memory_type| &memory_type.blocks)
            .filter(|block| block.memory.0 == memory)
            .flat_map(|block| &block.regions)
            .find_map(|region| match region.state {
                MemoryRegionState::Allocated { allocation_id, .. } if region.offset == offset => {
                    Some(allocation_id)
                }
                _ => None,
            })
            .ok_or_else(|| format!("the snapshot has no allocation at {offset} of memory {memory}"))
    }

    fn free(&mut self, pick: Pick) -> Checked {
        let Some(index) = self.pick_live(pick, |live| self.shares_its_block(live)) else {
            self.coverage.step("free: nothing is live");
            return Ok(());
        };
        let before = self.observe();
        let live = self.live.remove(index);
        let memory = live.memory();
        let identity = (
            live.allocation.memory(),
            live.allocation.offset(),
            live.allocation.size(),
            live.allocation.memory_type_index(),
        );
        let state = live.mapping_state();
        let was_mapped = before.memory_objects[&live.allocation.memory()].mapped;
        let Live {
            allocation,
            twin,
            twin_persistent,
            requested_size,
            alignment,
            name,
            raw_mappings,
            persistent,
            allocation_id,
            fill,
            zero_initialized,
        } = live;
        let result = unsafe { self.allocator.free(allocation) };

        if raw_mappings > 0 {
            let FreeError { allocation, error } = match result {
                Err(error) => error,
                Ok(()) => return Err("a mapped allocation was freed".to_string()),
            };
            ensure_eq!(
                error,
                AllocationError::StillMapped,
                "the error of freeing a mapped allocation"
            );
            ensure_eq!(
                (
                    allocation.memory(),
                    allocation.offset(),
                    allocation.size(),
                    allocation.memory_type_index()
                ),
                identity,
                "the allocation handed back by a refused free"
            );
            self.live.insert(
                index,
                Live {
                    allocation,
                    twin,
                    twin_persistent,
                    requested_size,
                    alignment,
                    name,
                    raw_mappings,
                    persistent,
                    allocation_id,
                    fill,
                    zero_initialized,
                },
            );
            self.coverage.step(format!("free refused: {state}"));
            return self.nothing_happened_since(&before, "a refused free");
        }

        ensure_eq!(result, Ok(()), "freeing an allocation that is {state}");
        let calls = self.fake.calls();
        let block_is_empty = !self.live.iter().any(|other| other.memory() == memory);
        if block_is_empty {
            let freed = self.block_freed_when_emptied(memory);
            let kept = freed.is_none();
            ensure_eq!(
                calls.free,
                before.calls.free + usize::from(!kept),
                "vkFreeMemory calls after the last allocation of a block was freed, when {}",
                match freed {
                    None => "the block is kept",
                    Some(freed) if freed == memory => "the block is freed",
                    Some(_) => "the block is kept and another empty block is freed",
                }
            );
            let block = self.blocks[&memory];
            self.coverage.note(match freed {
                None => "free: the empty block is kept",
                Some(_)
                    if block.own
                        || block.size > self.world.shared_block_size(block.memory_type) =>
                {
                    "free: the empty block is freed"
                }
                Some(freed) if freed == memory => "free: a second empty block is freed",
                Some(_) => "free: the larger of two empty blocks is kept",
            });
            if kept
                && self.blocks.iter().any(|(&other, other_block)| {
                    other != memory
                        && other_block.memory_type == block.memory_type
                        && self.taken_in(other).is_empty()
                })
            {
                self.coverage
                    .note("free: the empty block is kept beside one with other flags");
            }
            if let Some(freed) = freed {
                self.blocks.remove(&freed);
            }
            ensure!(
                calls.unmap - before.calls.unmap <= usize::from(was_mapped),
                "vkUnmapMemory calls while freeing a block: {} to {}",
                before.calls.unmap,
                calls.unmap
            );
            self.coverage
                .step(format!("free the last of a block: {state}"));
        } else {
            ensure_eq!(
                calls.free,
                before.calls.free,
                "vkFreeMemory calls while the block has other allocations"
            );
            let still_mapped = self.mapping_references_in(memory) > 0;
            ensure_eq!(
                calls.unmap - before.calls.unmap,
                usize::from(was_mapped && !still_mapped),
                "vkUnmapMemory calls after freeing an allocation that is {state}"
            );
            if was_mapped && !still_mapped {
                self.coverage
                    .note("free releases the last mapping of a block");
            }
            self.coverage.step(format!("free one of several: {state}"));
        }
        ensure_eq!(
            calls.allocate,
            before.calls.allocate,
            "vkAllocateMemory calls during a free"
        );
        ensure_eq!(
            calls.map,
            before.calls.map,
            "vkMapMemory calls during a free"
        );
        if let Some(twin) = twin {
            unsafe { self.twin.free(twin) }
                .map_err(|error| format!("the twin allocator refused the free: {error:?}"))?;
        }
        Ok(())
    }

    fn map_expectation(&mut self, index: usize) -> MapExpectation {
        let live = &self.live[index];
        if !self
            .flags_of(live.allocation.memory_type_index())
            .contains(VISIBLE)
        {
            return MapExpectation::NotHostVisible;
        }
        if self.mapping_references_in(live.memory()) > 0 {
            return MapExpectation::SharesTheMapping;
        }
        self.fault_of_the_next_map()
    }

    fn fault_of_the_next_map(&mut self) -> MapExpectation {
        match self.map_fault.take() {
            Some(MapFault::Fails(result)) => MapExpectation::Fails(result),
            Some(MapFault::ReturnsNull) => MapExpectation::ReturnsNull,
            Some(MapFault::ReturnsAddress(_)) | None => MapExpectation::MapsTheBlock,
        }
    }

    fn check_refused_map(
        &self,
        expectation: MapExpectation,
        error: Option<AllocationError>,
        before: &Observation,
        what: &str,
    ) -> Result<bool, String> {
        let calls = self.fake.calls();
        let (expected, maps, unmaps) = match expectation {
            MapExpectation::NotHostVisible => (AllocationError::NotHostVisible, 0, 0),
            MapExpectation::Fails(result) => (AllocationError::Vulkan(result), 1, 0),
            MapExpectation::ReturnsNull => (AllocationError::MappingFailed, 1, 1),
            MapExpectation::MapsTheBlock | MapExpectation::SharesTheMapping => return Ok(false),
        };
        ensure_eq!(error, Some(expected), "{what} with {expectation:?}");
        ensure_eq!(
            (
                calls.map - before.calls.map,
                calls.unmap - before.calls.unmap
            ),
            (maps, unmaps),
            "vkMapMemory and vkUnmapMemory calls of {what} with {expectation:?}"
        );
        self.state_is_as(before, what)?;
        Ok(true)
    }

    fn check_mapped(
        &self,
        index: usize,
        expectation: MapExpectation,
        pointer: usize,
        before: &Observation,
        what: &str,
    ) -> Checked {
        let live = &self.live[index];
        let calls = self.fake.calls();
        ensure_eq!(
            calls.map - before.calls.map,
            usize::from(expectation == MapExpectation::MapsTheBlock),
            "vkMapMemory calls of {what} with {expectation:?}"
        );
        ensure_eq!(
            calls.unmap,
            before.calls.unmap,
            "vkUnmapMemory calls of {what}"
        );
        let base = self
            .fake
            .base_address(live.allocation.memory())
            .ok_or("the device has not mapped the memory")?;
        ensure_eq!(
            pointer,
            base + live.allocation.offset() as usize,
            "the pointer of {what}"
        );
        Ok(())
    }

    fn map_memory(&mut self, pick: Pick) -> Checked {
        let Some(index) = self.pick_live(pick, |live| self.is_host_visible(live)) else {
            self.coverage.step("map_memory: nothing is live");
            return Ok(());
        };
        let before = self.observe();
        let state = self.live[index].mapping_state();
        let expectation = self.map_expectation(index);
        let result = unsafe { self.allocator.map_memory(&self.live[index].allocation) };
        self.coverage
            .step(format!("map_memory {expectation:?}: {state}"));
        if self.check_refused_map(expectation, result.clone().err(), &before, "map_memory")? {
            return Ok(());
        }
        let pointer = result.map_err(|error| format!("map_memory: {error:?}"))?;
        self.check_mapped(index, expectation, pointer as usize, &before, "map_memory")?;
        self.live[index].raw_mappings += 1;
        Ok(())
    }

    fn unmap_memory(&mut self, pick: Pick) -> Checked {
        let Some(index) = self.pick_live(pick, |live| live.raw_mappings > 0) else {
            self.coverage.step("unmap_memory: nothing is live");
            return Ok(());
        };
        let before = self.observe();
        let state = self.live[index].mapping_state();
        let result = unsafe { self.allocator.unmap_memory(&self.live[index].allocation) };
        if self.live[index].raw_mappings == 0 {
            ensure_eq!(
                result,
                Err(AllocationError::NotMapped),
                "unmap_memory of an allocation that is {state}"
            );
            self.coverage.step(format!("unmap_memory refused: {state}"));
            return self.nothing_happened_since(&before, "a refused unmap_memory");
        }
        ensure_eq!(
            result,
            Ok(()),
            "unmap_memory of an allocation that is {state}"
        );
        self.live[index].raw_mappings -= 1;
        let unmapped = self.mapping_references_in(self.live[index].memory()) == 0;
        let calls = self.fake.calls();
        ensure_eq!(
            calls.unmap - before.calls.unmap,
            usize::from(unmapped),
            "vkUnmapMemory calls of unmap_memory"
        );
        ensure_eq!(
            calls.map,
            before.calls.map,
            "vkMapMemory calls of unmap_memory"
        );
        self.coverage.step(format!(
            "unmap_memory {}: {state}",
            if unmapped {
                "unmaps the block"
            } else {
                "keeps the block mapped"
            }
        ));
        Ok(())
    }

    fn map_persistent(&mut self, pick: Pick) -> Checked {
        let Some(index) = self.pick_live(pick, |live| self.is_host_visible(live)) else {
            self.coverage.step("map_persistent: nothing is live");
            return Ok(());
        };
        let before = self.observe();
        let state = self.live[index].mapping_state();
        if let Some(pointer) = self.live[index].persistent {
            let result = unsafe {
                self.allocator
                    .map_persistent(&mut self.live[index].allocation)
            };
            ensure_eq!(
                result,
                Ok(pointer),
                "map_persistent of an allocation that is {state}"
            );
            ensure_eq!(
                self.live[index].allocation.mapped_ptr(),
                Some(pointer),
                "mapped_ptr() after a repeated map_persistent"
            );
            self.coverage.step(format!("map_persistent again: {state}"));
            return self.nothing_happened_since(&before, "a repeated map_persistent");
        }
        let expectation = self.map_expectation(index);
        let result = unsafe {
            self.allocator
                .map_persistent(&mut self.live[index].allocation)
        };
        self.coverage
            .step(format!("map_persistent {expectation:?}: {state}"));
        if self.check_refused_map(expectation, result.clone().err(), &before, "map_persistent")? {
            ensure_eq!(
                self.live[index].allocation.mapped_ptr(),
                None,
                "mapped_ptr() after a refused map_persistent"
            );
            return Ok(());
        }
        let pointer = result.map_err(|error| format!("map_persistent: {error:?}"))?;
        ensure_eq!(
            self.live[index].allocation.mapped_ptr(),
            Some(pointer),
            "mapped_ptr() after map_persistent"
        );
        self.check_mapped(
            index,
            expectation,
            pointer.as_ptr() as usize,
            &before,
            "map_persistent",
        )?;
        self.live[index].persistent = Some(pointer);
        Ok(())
    }

    fn check_synchronized(
        &self,
        index: usize,
        kind: Synchronization,
        logged_before: usize,
        logged_at_least: usize,
        requested: (u64, u64),
    ) -> Checked {
        let live = &self.live[index];
        let logged = self.fake.synchronized();
        let block = self.blocks[&live.memory()];
        if self.flags_of(block.memory_type).contains(COHERENT) {
            ensure_eq!(
                logged.len(),
                logged_before,
                "ranges given to the device by {kind:?} of coherent memory"
            );
            return Ok(());
        }
        ensure!(
            logged.len() >= logged_before + logged_at_least && logged_at_least == 1,
            "no range was given to the device by {kind:?}"
        );
        let SynchronizedRange {
            kind: logged_kind,
            memory,
            offset,
            size,
        } = logged[logged_before];
        ensure_eq!(logged_kind, kind, "the command that was called");
        ensure_eq!(memory, live.allocation.memory(), "the memory of the range");
        let end = if size == vk::WHOLE_SIZE {
            block.size
        } else {
            offset + size
        };
        let (start_of_allocation, length) = live.range();
        let (requested_start, requested_end) = requested;
        ensure!(
            offset <= requested_start && requested_end <= end,
            "the range {offset}..{end} does not cover the bytes {requested_start}..{requested_end} \
             of the allocation at {start_of_allocation} of {length} bytes"
        );
        let atom = self.world.atom();
        let whole_start = start_of_allocation / atom * atom;
        let whole_end = (start_of_allocation + length)
            .div_ceil(atom)
            .checked_mul(atom)
            .map_or(block.size, |whole_end| whole_end.min(block.size));
        ensure!(
            whole_start <= offset && end <= whole_end,
            "the range {offset}..{end} leaves the range {whole_start}..{whole_end} of the whole \
             allocation at {start_of_allocation} of {length} bytes"
        );
        let widened_start = requested_start / atom * atom;
        let widened_end = requested_end
            .div_ceil(atom)
            .checked_mul(atom)
            .map_or(block.size, |widened_end| widened_end.min(block.size));
        ensure_eq!(
            (offset, end),
            (widened_start, widened_end),
            "the range given for the bytes {requested_start}..{requested_end}, widened to \
             multiples of {atom} within the block of {} bytes",
            block.size
        );
        for other in &self.live {
            let (other_start, other_length) = other.range();
            let apart = other.memory() != live.memory()
                || other_start == start_of_allocation
                || other_start + other_length <= offset
                || end <= other_start;
            ensure!(
                apart,
                "the range {offset}..{end} of the allocation at {start_of_allocation} reaches \
                 into the allocation at {other_start} of {other_length} bytes"
            );
        }
        Ok(())
    }

    fn synchronize(&mut self, pick: Pick, kind: Synchronization) -> Checked {
        let Some(index) = self.pick_live(pick, |live| live.mapping_references() > 0) else {
            self.coverage.step(format!("{kind:?}: nothing is live"));
            return Ok(());
        };
        let before = self.observe();
        let state = self.live[index].mapping_state();
        let allocation = &self.live[index].allocation;
        let result = unsafe {
            match kind {
                Synchronization::Flush => self.allocator.flush_allocation(allocation),
                Synchronization::Invalidate => self.allocator.invalidate_allocation(allocation),
            }
        };
        if self.live[index].mapping_references() == 0 {
            ensure_eq!(
                result,
                Err(AllocationError::NotMapped),
                "{kind:?} of an allocation that is not mapped"
            );
            self.coverage.step(format!("{kind:?} refused: {state}"));
            return self.nothing_happened_since(&before, "a refused flush or invalidate");
        }
        if self.is_coherent(&self.live[index]) {
            ensure_eq!(
                result,
                Ok(()),
                "{kind:?} of coherent memory that is {state}"
            );
            self.coverage.step(format!("{kind:?}: {state}"));
            self.coverage
                .note(format!("{kind:?} makes no Vulkan call for coherent memory"));
            return self
                .nothing_happened_since(&before, "a flush or invalidate of coherent memory");
        }
        let expected = match self.synchronization_fails.take() {
            Some(failure) => {
                self.coverage.step(format!("{kind:?} fails on the device"));
                self.coverage
                    .note(format!("{kind:?} fails on the device with {failure:?}"));
                Err(AllocationError::Vulkan(failure))
            }
            None => {
                self.coverage.step(format!("{kind:?}: {state}"));
                Ok(())
            }
        };
        ensure_eq!(
            result,
            expected,
            "{kind:?} of an allocation that is {state}"
        );
        let (start, length) = self.live[index].range();
        self.check_synchronized(index, kind, before.synchronized, 1, (start, start + length))?;
        ensure_eq!(
            self.fake.synchronized().len(),
            before.synchronized + 1,
            "ranges given to the device by one {kind:?}"
        );
        self.state_is_as(&before, "a flush or invalidate")
    }

    fn synchronize_range(&mut self, pick: Pick, kind: Synchronization, span: Span) -> Checked {
        let name = range_function(kind);
        let Some(index) = self.pick_live(pick, |live| live.mapping_references() > 0) else {
            self.coverage.step(format!("{name}: nothing is live"));
            return Ok(());
        };
        let before = self.observe();
        let state = self.live[index].mapping_state();
        let (start_of_allocation, length) = self.live[index].range();
        let (offset, size) = span.resolve(length);
        let allocation = &self.live[index].allocation;
        let result = unsafe {
            match kind {
                Synchronization::Flush => self
                    .allocator
                    .flush_allocation_range(allocation, offset, size),
                Synchronization::Invalidate => self
                    .allocator
                    .invalidate_allocation_range(allocation, offset, size),
            }
        };
        let what = format!("{name}({offset}, {size}) of an allocation of {length} bytes");
        let inside = offset.checked_add(size).is_some_and(|end| end <= length);
        let mapped = self.live[index].mapping_references() > 0;
        if !mapped || !inside {
            let (expected, outcome) = match (inside, mapped) {
                (false, true) => (
                    AllocationError::RangeOutOfBounds,
                    format!("{name} outside the allocation"),
                ),
                (false, false) => (
                    AllocationError::RangeOutOfBounds,
                    format!("{name} outside an allocation that is not mapped"),
                ),
                (true, _) => (
                    AllocationError::NotMapped,
                    format!("{name} refused: {state}"),
                ),
            };
            ensure_eq!(result, Err(expected), "{what} that is {state}");
            self.coverage.step(outcome);
            return self
                .nothing_happened_since(&before, "a refused flush or invalidate of a range");
        }
        if size == 0 || self.is_coherent(&self.live[index]) {
            ensure_eq!(result, Ok(()), "{what} that is {state}");
            self.coverage.step(if size == 0 {
                format!("{name} of 0 bytes")
            } else {
                format!("{name} of coherent memory")
            });
            return self.nothing_happened_since(
                &before,
                "a flush or invalidate of an empty range or of coherent memory",
            );
        }
        let expected = match self.synchronization_fails.take() {
            Some(failure) => {
                self.coverage.step(format!("{name} fails on the device"));
                self.coverage
                    .note(format!("{name} fails on the device with {failure:?}"));
                Err(AllocationError::Vulkan(failure))
            }
            None => {
                self.coverage.step(format!("{name}: {state}"));
                Ok(())
            }
        };
        ensure_eq!(result, expected, "{what} that is {state}");
        let start = start_of_allocation + offset;
        self.check_synchronized(index, kind, before.synchronized, 1, (start, start + size))?;
        if size < length {
            self.coverage
                .note(format!("{name} of a part of the allocation"));
        }
        ensure_eq!(
            self.fake.synchronized().len(),
            before.synchronized + 1,
            "ranges given to the device by one {name}"
        );
        self.state_is_as(&before, "a flush or invalidate of a range")
    }

    fn guard(&mut self, pick: Pick, guard_use: GuardUse) -> Checked {
        let Some(index) = self.pick_live(pick, |live| self.is_host_visible(live)) else {
            self.coverage.step("map: nothing is live");
            return Ok(());
        };
        let before = self.observe();
        let state = self.live[index].mapping_state();
        let expectation = self.map_expectation(index);
        self.coverage.step(format!("map {expectation:?}: {state}"));
        let fill = (self.live[index].allocation_id % 251) as u8 + 1;
        let length = self.live[index].allocation.size() as usize;
        let untouched_and_zeroed =
            self.live[index].zero_initialized && self.live[index].fill.is_none();
        let coherent = self.is_coherent(&self.live[index]);

        let Self {
            allocator,
            live,
            fake,
            synchronization_fails,
            ..
        } = self;
        let used = unsafe { allocator.map(&live[index].allocation) }.map(
            |mut mapped| -> Result<GuardUsed, String> {
                let pointer = mapped.as_ptr() as usize;
                let bytes = unsafe { mapped.as_bytes_mut() };
                ensure_eq!(bytes.len(), length, "the length of the mapped bytes");
                ensure_eq!(
                    bytes.as_ptr() as usize,
                    pointer,
                    "the address of the mapped bytes"
                );
                ensure!(
                    !untouched_and_zeroed || bytes.iter().all(|&byte| byte == 0),
                    "a zero-initialized allocation holds bytes that are not 0 before its first write"
                );
                bytes.fill(fill);

                let (range_offset, range_size) = (
                    usize::try_from(guard_use.range_offset).unwrap_or(usize::MAX),
                    usize::try_from(guard_use.range_size).unwrap_or(usize::MAX),
                );
                let inside = range_offset
                    .checked_add(range_size)
                    .is_some_and(|end| end <= length);
                let expected = inside.then_some((pointer.wrapping_add(range_offset), range_size));
                ensure_eq!(
                    mapped
                        .byte_range(range_offset, range_size)
                        .map(|bytes| (bytes.as_ptr() as usize, bytes.len())),
                    expected,
                    "byte_range({range_offset}, {range_size}) of {length} bytes"
                );
                ensure_eq!(
                    mapped
                        .byte_range_mut(range_offset, range_size)
                        .map(|bytes| (bytes.as_ptr() as usize, bytes.len())),
                    expected,
                    "byte_range_mut({range_offset}, {range_size}) of {length} bytes"
                );

                let mut synchronized = Vec::new();
                for (wanted, kind) in [
                    (guard_use.flush, Synchronization::Flush),
                    (guard_use.invalidate, Synchronization::Invalidate),
                ] {
                    if !wanted {
                        continue;
                    }
                    let logged_before = fake.synchronized().len();
                    let result = unsafe {
                        match kind {
                            Synchronization::Flush => mapped.flush(),
                            Synchronization::Invalidate => mapped.invalidate(),
                        }
                    };
                    let expected = match synchronization_fails.take_if(|_| !coherent) {
                        Some(failure) => Err(AllocationError::Vulkan(failure)),
                        None => Ok(()),
                    };
                    ensure_eq!(result, expected, "{kind:?} through the guard");
                    synchronized.push((kind, logged_before));
                }

                let mut ranges = Vec::new();
                for (wanted, kind) in [
                    (guard_use.flush_range, Synchronization::Flush),
                    (guard_use.invalidate_range, Synchronization::Invalidate),
                ] {
                    if !wanted {
                        continue;
                    }
                    let name = guard_range_function(kind);
                    let logged_before = fake.synchronized().len();
                    let result = unsafe {
                        match kind {
                            Synchronization::Flush => mapped.flush_range(range_offset, range_size),
                            Synchronization::Invalidate => {
                                mapped.invalidate_range(range_offset, range_size)
                            }
                        }
                    };
                    let calls_the_device = inside && range_size > 0 && !coherent;
                    let expected = if inside {
                        match synchronization_fails.take_if(|_| calls_the_device) {
                            Some(failure) => Err(AllocationError::Vulkan(failure)),
                            None => Ok(()),
                        }
                    } else {
                        Err(AllocationError::RangeOutOfBounds)
                    };
                    ensure_eq!(
                        result,
                        expected,
                        "{name}({range_offset}, {range_size}) of {length} bytes through the guard"
                    );
                    ensure_eq!(
                        fake.synchronized().len(),
                        logged_before + usize::from(calls_the_device),
                        "ranges given to the device by {name}({range_offset}, {range_size}) of \
                         {length} bytes through the guard"
                    );
                    let event = if !inside {
                        format!("{name} through the guard outside the allocation")
                    } else if range_size == 0 {
                        format!("{name} through the guard of 0 bytes")
                    } else if coherent {
                        format!("{name} through the guard of coherent memory")
                    } else {
                        format!("{name} through the guard")
                    };
                    ranges.push(GuardRange {
                        kind,
                        logged_before,
                        requested: calls_the_device
                            .then_some((range_offset as u64, range_size as u64)),
                        event,
                    });
                }
                Ok((pointer, synchronized, ranges))
            },
        );
        let (pointer, synchronized, ranges) = match used {
            Ok(used) => used?,
            Err(error) => {
                let refusal =
                    self.check_refused_map(expectation, Some(error.clone()), &before, "map")?;
                ensure!(refusal, "map with {expectation:?}: {error:?}");
                return Ok(());
            }
        };
        ensure!(
            !matches!(
                expectation,
                MapExpectation::NotHostVisible
                    | MapExpectation::Fails(_)
                    | MapExpectation::ReturnsNull
            ),
            "map succeeded with {expectation:?}"
        );

        let calls = self.fake.calls();
        ensure_eq!(
            calls.map - before.calls.map,
            usize::from(expectation == MapExpectation::MapsTheBlock),
            "vkMapMemory calls of map with {expectation:?}"
        );
        let unmapped = self.mapping_references_in(self.live[index].memory()) == 0;
        ensure_eq!(
            calls.unmap - before.calls.unmap,
            usize::from(unmapped),
            "vkUnmapMemory calls after the guard of an allocation that is {state} was dropped"
        );
        let base = self
            .fake
            .base_address(self.live[index].allocation.memory())
            .ok_or("the device has not mapped the memory")?;
        ensure_eq!(
            pointer,
            base + self.live[index].allocation.offset() as usize,
            "the pointer of the guard"
        );
        let (start, length) = self.live[index].range();
        for (kind, logged_before) in synchronized {
            self.check_synchronized(index, kind, logged_before, 1, (start, start + length))?;
            self.coverage.note(if coherent {
                format!("{kind:?} through the guard makes no Vulkan call for coherent memory")
            } else {
                format!("{kind:?} through the guard")
            });
        }
        for range in ranges {
            if let Some((offset, size)) = range.requested {
                self.check_synchronized(
                    index,
                    range.kind,
                    range.logged_before,
                    1,
                    (start + offset, start + offset + size),
                )?;
            }
            self.coverage.note(range.event);
        }
        self.live[index].fill = Some(fill);
        self.state_is_as(&before, "a dropped guard")
    }

    fn free_all(&mut self) -> Checked {
        let before = self.observe();
        let mapped_blocks = before
            .memory_objects
            .values()
            .filter(|memory| memory.mapped)
            .count();
        let freed = unsafe { self.allocator.free_all() };
        ensure_eq!(freed, self.live.len(), "the count free_all returns");
        let calls = self.fake.calls();
        ensure_eq!(
            calls.free - before.calls.free,
            self.blocks.len(),
            "vkFreeMemory calls of free_all"
        );
        ensure_eq!(
            self.fake.memory_objects(),
            HashMap::new(),
            "memory left on the device after free_all"
        );
        self.coverage.step(match (self.live.len(), mapped_blocks) {
            (0, _) => "free_all: nothing is live",
            (_, 0) => "free_all: nothing is mapped",
            _ => "free_all: with mapped blocks",
        });
        self.blocks.clear();
        self.stale.extend(
            self.live
                .drain(..)
                .map(|live| (live.allocation, live.persistent)),
        );
        unsafe { self.twin.free_all() };
        Ok(())
    }

    fn free_empty_blocks(&mut self) -> Checked {
        let before = self.observe();
        let empty = self
            .blocks
            .keys()
            .copied()
            .filter(|&memory| self.taken_in(memory).is_empty())
            .collect::<Vec<_>>();
        let freed = unsafe { self.allocator.free_empty_blocks() };
        ensure_eq!(freed, empty.len(), "the count free_empty_blocks returns");
        let calls = self.fake.calls();
        ensure_eq!(
            calls.free - before.calls.free,
            empty.len(),
            "vkFreeMemory calls of free_empty_blocks"
        );
        ensure_eq!(
            (calls.allocate, calls.map, calls.unmap),
            (before.calls.allocate, before.calls.map, before.calls.unmap),
            "other calls of free_empty_blocks"
        );
        for memory in &empty {
            self.blocks.remove(memory);
        }
        self.coverage.step(if empty.is_empty() {
            "free_empty_blocks: no block is empty"
        } else {
            "free_empty_blocks: frees a block"
        });
        let twin_freed = unsafe { self.twin.free_empty_blocks() };
        ensure_eq!(
            twin_freed,
            freed,
            "the count free_empty_blocks returns for the twin"
        );
        Ok(())
    }

    fn use_stale(&mut self, pick: Pick, handle_use: HandleUse) -> Checked {
        let Some(index) = pick.among(self.stale.len()) else {
            self.coverage.step("stale handle: none exists");
            return Ok(());
        };
        let before = self.observe();
        let (stale, pointer) = self.stale.remove(index);
        let aliases_live = self.live.iter().any(|live| {
            live.allocation.memory() == stale.memory() && live.allocation.offset() == stale.offset()
        });
        let stale = refuse(&mut self.allocator, stale, pointer, handle_use)?;
        self.stale.insert(index, (stale, pointer));
        self.coverage.step(format!("stale handle: {handle_use:?}"));
        if aliases_live {
            self.coverage
                .note("stale handle at the place of a live allocation");
        }
        self.nothing_happened_since(&before, "the use of a stale allocation")
    }

    fn use_foreign(&mut self, pick: Pick, handle_use: HandleUse) -> Checked {
        let Some(index) = pick.among(self.live.len()) else {
            self.coverage.step("foreign handle: nothing is live");
            return Ok(());
        };
        let before = self.observe();
        let foreign = self.live[index]
            .twin
            .take()
            .ok_or("the live allocation has no twin")?;
        let foreign = refuse(
            &mut self.allocator,
            foreign,
            self.live[index].twin_persistent,
            handle_use,
        )?;
        self.live[index].twin = Some(foreign);
        self.coverage
            .step(format!("foreign handle: {handle_use:?}"));
        self.nothing_happened_since(&before, "the use of an allocation of another allocator")
    }

    fn check(&self) -> Checked {
        ensure_eq!(
            self.fake.misuse(),
            Vec::<String>::new(),
            "invalid calls to the device"
        );
        ensure_eq!(
            self.twin_fake.misuse(),
            Vec::<String>::new(),
            "invalid calls to the twin device"
        );

        let mut expected_objects = HashMap::new();
        for (&memory, block) in &self.blocks {
            expected_objects.insert(
                vk::DeviceMemory(memory),
                MemoryObject {
                    size: block.size,
                    memory_type_index: block.memory_type,
                    mapped: self.mapping_references_in(memory) > 0,
                },
            );
        }
        ensure_eq!(
            self.fake.memory_objects(),
            expected_objects,
            "the memory the device holds"
        );

        let snapshot = self.allocator.snapshot();
        let stats = self.allocator.stats();
        ensure_eq!(snapshot.stats, stats, "the stats inside the snapshot");

        let mut expected_live = Vec::new();
        let mut seen_blocks = BTreeSet::new();
        let mut seen_ids = BTreeSet::new();
        let mut totals = (0u64, 0u64, 0u64, 0usize, 0usize);
        let mut previous_type = None;
        ensure_eq!(
            snapshot.memory_types.len(),
            stats.memory_types.len(),
            "memory types in the snapshot and in the stats"
        );
        for (memory_type, type_stats) in snapshot.memory_types.iter().zip(&stats.memory_types) {
            let index = memory_type.memory_type_index;
            ensure!(
                previous_type.is_none_or(|previous| previous < index),
                "memory types are not in increasing order"
            );
            previous_type = Some(index);
            ensure_eq!(
                memory_type.stats,
                *type_stats,
                "the stats of memory type {index}"
            );
            ensure_eq!(
                type_stats.memory_type_index,
                index,
                "the index in the stats of memory type {index}"
            );
            ensure_eq!(
                Some(memory_type.property_flags),
                self.world.memory_types.get(index as usize).map(|t| t.flags),
                "the property flags of memory type {index}"
            );
            ensure_eq!(
                self.allocator.memory_type_flags(index),
                Some(memory_type.property_flags),
                "memory_type_flags({index})"
            );
            ensure!(
                !memory_type.blocks.is_empty(),
                "memory type {index} is listed without blocks"
            );
            let mut type_totals = (0u64, 0u64, 0u64, 0usize, 0usize);
            let mut empty_blocks = BTreeMap::<u32, usize>::new();
            let mut previous_block = None;
            for block in &memory_type.blocks {
                let memory = block.memory.0;
                ensure!(
                    previous_block.is_none_or(|previous| previous < block.block_index),
                    "blocks of memory type {index} are not in increasing block_index order"
                );
                previous_block = Some(block.block_index);
                let Some(model) = self.blocks.get(&memory) else {
                    return Err(format!(
                        "the snapshot has an unknown block {:?}",
                        block.memory
                    ));
                };
                ensure!(
                    seen_blocks.insert(memory),
                    "{:?} is listed twice",
                    block.memory
                );
                ensure_eq!(
                    (
                        block.size,
                        index,
                        block.dedicated,
                        block.memory_allocate_flags,
                        block.block_index,
                        block.resource_class
                    ),
                    (
                        model.size,
                        model.memory_type,
                        model.own,
                        model.allocate_flags,
                        model.block_index,
                        if model.linear {
                            AllocationResourceClass::Linear
                        } else {
                            AllocationResourceClass::Optimal
                        }
                    ),
                    "block {:?}",
                    block.memory
                );

                let mut end = 0;
                let mut previous_free = false;
                let mut allocated = Vec::new();
                let mut free = Vec::new();
                for region in &block.regions {
                    ensure_eq!(
                        region.offset,
                        end,
                        "the start of a region of {:?}",
                        block.memory
                    );
                    ensure!(region.size > 0, "an empty region in {:?}", block.memory);
                    end = region.offset + region.size;
                    match region.state {
                        MemoryRegionState::Free => {
                            ensure!(
                                !previous_free,
                                "two free regions are adjacent in {:?}",
                                block.memory
                            );
                            previous_free = true;
                            free.push(region.size);
                        }
                        MemoryRegionState::Allocated {
                            allocation_id,
                            mapped_count,
                        } => {
                            previous_free = false;
                            ensure!(
                                seen_ids.insert(allocation_id),
                                "allocation id {allocation_id} appears twice"
                            );
                            allocated.push((
                                region.offset,
                                region.size,
                                allocation_id,
                                mapped_count,
                            ));
                        }
                    }
                }
                ensure_eq!(
                    end,
                    block.size,
                    "the end of the regions of {:?}",
                    block.memory
                );

                let mut expected_allocated = self
                    .live
                    .iter()
                    .filter(|live| live.memory() == memory)
                    .map(|live| {
                        (
                            live.allocation.offset(),
                            live.allocation.size(),
                            live.allocation_id,
                            live.mapping_references(),
                        )
                    })
                    .collect::<Vec<_>>();
                expected_allocated.sort_unstable();
                ensure_eq!(
                    allocated,
                    expected_allocated,
                    "the allocated regions of {:?}",
                    block.memory
                );
                if allocated.is_empty() {
                    *empty_blocks
                        .entry(model.allocate_flags.as_raw())
                        .or_default() += 1;
                    ensure!(
                        !model.own && model.size <= self.world.shared_block_size(index),
                        "{:?} is kept without allocations, but it is not a shared block of at \
                         most the size of a new shared block of its memory type",
                        block.memory
                    );
                }
                let allocated_bytes = allocated.iter().map(|region| region.1).sum::<u64>();
                ensure_eq!(
                    (
                        block.allocated_bytes,
                        block.free_bytes,
                        block.allocated_region_count,
                        block.free_region_count,
                        block.largest_free_region_bytes
                    ),
                    (
                        allocated_bytes,
                        block.size - allocated_bytes,
                        allocated.len(),
                        free.len(),
                        free.iter().copied().max().unwrap_or(0)
                    ),
                    "the totals of {:?}",
                    block.memory
                );
                type_totals.0 += block.size;
                type_totals.1 += allocated_bytes;
                type_totals.2 += block.size - allocated_bytes;
                type_totals.3 += allocated.len();
                type_totals.4 += 1;

                let mut in_block = self
                    .live
                    .iter()
                    .filter(|live| live.memory() == memory)
                    .collect::<Vec<_>>();
                in_block.sort_unstable_by_key(|live| live.allocation.offset());
                expected_live.extend(in_block.into_iter().map(|live| LiveAllocation {
                    name: live.name.clone(),
                    memory: live.allocation.memory(),
                    offset: live.allocation.offset(),
                    size: live.allocation.size(),
                    memory_type_index: index,
                }));
            }
            ensure!(
                empty_blocks.values().all(|&count| count <= 1),
                "memory type {index} keeps more than one empty block with the same allocate \
                 flags: {empty_blocks:?}"
            );
            ensure_eq!(
                (
                    type_stats.total_block_bytes,
                    type_stats.allocated_bytes,
                    type_stats.free_bytes,
                    type_stats.allocation_count,
                    type_stats.block_count
                ),
                type_totals,
                "the totals of memory type {index}"
            );
            totals.0 += type_totals.0;
            totals.1 += type_totals.1;
            totals.2 += type_totals.2;
            totals.3 += type_totals.3;
            totals.4 += type_totals.4;
        }
        ensure_eq!(
            seen_blocks.len(),
            self.blocks.len(),
            "blocks in the snapshot"
        );
        ensure_eq!(
            (
                stats.total_block_bytes,
                stats.allocated_bytes,
                stats.free_bytes,
                stats.allocation_count,
                stats.block_count
            ),
            totals,
            "the totals of the allocator"
        );
        ensure_eq!(
            self.allocator.live_allocations(),
            expected_live,
            "live_allocations()"
        );
        ensure_eq!(
            self.allocator.live_allocation_count(),
            self.live.len(),
            "live_allocation_count()"
        );
        ensure_eq!(
            self.allocator.is_empty(),
            self.live.is_empty(),
            "is_empty()"
        );

        for live in &self.live {
            let flags = self.flags_of(live.allocation.memory_type_index());
            ensure_eq!(
                live.allocation.memory_properties(),
                flags,
                "memory_properties() of a live allocation"
            );
            ensure_eq!(
                live.allocation.mapped_ptr(),
                live.persistent,
                "mapped_ptr()"
            );
            if let Some(pointer) = live.persistent {
                let base = self
                    .fake
                    .base_address(live.allocation.memory())
                    .ok_or("the device has not mapped persistently mapped memory")?;
                ensure_eq!(
                    pointer.as_ptr() as usize,
                    base + live.allocation.offset() as usize,
                    "the persistent pointer"
                );
            }
            if let Some(fill) = live.fill {
                let (offset, size) = live.range();
                let bytes = self
                    .fake
                    .bytes(live.allocation.memory(), offset, size)
                    .ok_or("the device lost the bytes of an allocation")?;
                ensure!(
                    bytes.iter().all(|&byte| byte == fill),
                    "the {size} bytes at {offset} of {:?} were overwritten",
                    live.allocation.memory()
                );
            }
        }

        let layout = |snapshot: &AllocatorSnapshot| {
            snapshot
                .memory_types
                .iter()
                .flat_map(|memory_type| &memory_type.blocks)
                .map(|block| {
                    (
                        block.memory,
                        block.block_index,
                        block.size,
                        block
                            .regions
                            .iter()
                            .map(|region| {
                                (
                                    region.offset,
                                    region.size,
                                    region.state == MemoryRegionState::Free,
                                )
                            })
                            .collect::<Vec<_>>(),
                    )
                })
                .collect::<Vec<_>>()
        };
        ensure_eq!(
            layout(&self.twin.snapshot()),
            layout(&snapshot),
            "the layout of an allocator given the same requests"
        );
        Ok(())
    }
}

fn create_desc<'a>(
    request: &Request,
    name: Option<&'a str>,
    resource: u64,
) -> AllocationCreateDesc<'a> {
    AllocationCreateDesc {
        name,
        requirements: vk::MemoryRequirements {
            size: request.size,
            alignment: request.alignment,
            memory_type_bits: request.memory_type_bits,
        },
        location: request.location.memory_location(),
        linear: request.linear,
        memory_allocate_flags: request.allocate_flags(),
        export_handle_types: request.export_handle_types(),
        mapped: request.mapped,
        allocation_scheme: match request.scheme {
            Scheme::Managed => AllocationScheme::GpuAllocatorManaged,
            Scheme::DedicatedBuffer => AllocationScheme::DedicatedBuffer(vk::Buffer(resource)),
            Scheme::DedicatedImage => AllocationScheme::DedicatedImage(vk::Image(resource)),
        },
    }
}

fn refuse(
    allocator: &mut Allocator,
    mut allocation: Allocation,
    pointer: Option<NonNull<u8>>,
    handle_use: HandleUse,
) -> Result<Allocation, String> {
    let invalid = Some(AllocationError::InvalidAllocation);
    ensure_eq!(
        allocation.mapped_ptr(),
        pointer,
        "mapped_ptr() of an allocation that is not held, before {handle_use:?}"
    );
    unsafe {
        let error = match handle_use {
            HandleUse::Free => {
                let identity = (allocation.memory(), allocation.offset(), allocation.size());
                return match allocator.free(allocation) {
                    Err(FreeError {
                        allocation,
                        error: AllocationError::InvalidAllocation,
                    }) if (allocation.memory(), allocation.offset(), allocation.size())
                        == identity
                        && allocation.mapped_ptr() == pointer =>
                    {
                        Ok(allocation)
                    }
                    other => Err(format!("free of an allocation that is not held: {other:?}")),
                };
            }
            HandleUse::MapMemory => allocator.map_memory(&allocation).err(),
            HandleUse::Guard => allocator.map(&allocation).err(),
            HandleUse::MapPersistent => allocator.map_persistent(&mut allocation).err(),
            HandleUse::UnmapMemory => allocator.unmap_memory(&allocation).err(),
            HandleUse::Flush => allocator.flush_allocation(&allocation).err(),
            HandleUse::Invalidate => allocator.invalidate_allocation(&allocation).err(),
            HandleUse::FlushRange => allocator
                .flush_allocation_range(&allocation, 0, allocation.size())
                .err(),
            HandleUse::InvalidateRange => allocator
                .invalidate_allocation_range(&allocation, 0, allocation.size())
                .err(),
        };
        ensure_eq!(
            error,
            invalid,
            "{handle_use:?} of an allocation that is not held"
        );
    }
    ensure_eq!(
        allocation.mapped_ptr(),
        pointer,
        "mapped_ptr() of an allocation that is not held, after {handle_use:?}"
    );
    Ok(allocation)
}
