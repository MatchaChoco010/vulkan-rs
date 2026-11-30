use std::fmt;
use std::ptr::NonNull;

use vulkan::vk;

use crate::memory_type::MemoryLocation;

/// What [`Allocator::allocate`](crate::Allocator::allocate) is asked to allocate.
///
/// For a buffer or an image, [`Allocator::create_buffer`](crate::Allocator::create_buffer)
/// and [`Allocator::create_image`](crate::Allocator::create_image) make this description
/// from the create info and the memory requirements of the resource, and take only a
/// [`ResourceAllocationDesc`](crate::ResourceAllocationDesc). Fill it in yourself for a
/// resource that you create and bind yourself.
///
/// Create it with [`AllocationCreateDesc::new`], which takes the fields every
/// allocation states and gives the others the values most allocations use, then change
/// only the fields an allocation needs, with struct update syntax or by assigning to
/// them. Every field is public.
///
/// ```
/// use vulkan::vk;
/// use vulkan_alloc::{AllocationCreateDesc, MemoryLocation};
///
/// fn vertex_buffer(requirements: vk::MemoryRequirements) -> AllocationCreateDesc<'static> {
///     AllocationCreateDesc {
///         name: Some("vertices"),
///         ..AllocationCreateDesc::new(requirements, MemoryLocation::GpuOnly, true)
///     }
/// }
/// ```
#[derive(Copy, Clone)]
pub struct AllocationCreateDesc<'a> {
    /// A name for diagnostics, reported by
    /// [`Allocator::live_allocations`](crate::Allocator::live_allocations) and in the
    /// error log of an allocator dropped with live allocations. The allocator stores a
    /// copy, so the string only has to live for the call.
    pub name: Option<&'a str>,
    /// The memory requirements of the resource, as returned by
    /// `vkGetBufferMemoryRequirements` or `vkGetImageMemoryRequirements`.
    ///
    /// Only memory types whose bit is set in `memory_type_bits` are considered. A `size`
    /// of 0 is rejected with
    /// [`AllocationError::InvalidAllocationCreateDesc`](crate::AllocationError::InvalidAllocationCreateDesc),
    /// and a `size` larger than the memory heap of every memory type that may be chosen
    /// with [`AllocationError::OutOfMemory`](crate::AllocationError::OutOfMemory) (see
    /// [`Allocator::allocate`](crate::Allocator::allocate) for when the heap is known).
    ///
    /// The allocation's offset is a multiple of `alignment`, and an `alignment` of 0 is
    /// treated as 1. A caller may raise `alignment` to a larger power of two, for
    /// example to align a device address. An `alignment` that is neither 0 nor a power
    /// of two is rejected with
    /// [`AllocationError::InvalidAllocationCreateDesc`](crate::AllocationError::InvalidAllocationCreateDesc).
    /// The allocator combines `alignment` with other alignments (see
    /// [`AllocatorCreateDesc::non_coherent_atom_size`](crate::AllocatorCreateDesc::non_coherent_atom_size))
    /// by taking the largest, which is a multiple of each of them.
    pub requirements: vk::MemoryRequirements,
    /// The memory property flags the memory type must have and should have.
    pub location: MemoryLocation,
    /// Whether the resource is a linear resource, as the Vulkan specification defines
    /// the term.
    ///
    /// `true` for:
    ///
    /// - buffers, including those that hold a `VkAccelerationStructureKHR`;
    /// - images created with [`vk::ImageTiling::LINEAR`];
    /// - images created with [`vk::ImageTiling::DRM_FORMAT_MODIFIER_EXT`] whose modifier
    ///   is `DRM_FORMAT_MOD_LINEAR`;
    /// - `VkAccelerationStructureNV` objects;
    /// - tensors created with [`vk::TensorTilingARM::LINEAR`].
    ///
    /// `false` for the non-linear resources: images created with
    /// [`vk::ImageTiling::OPTIMAL`], images with any other DRM format modifier, and
    /// tensors with another tiling.
    ///
    /// [`Allocator::create_buffer`](crate::Allocator::create_buffer) and
    /// [`Allocator::create_image`](crate::Allocator::create_image) set it by this rule,
    /// querying the modifier of an image with a DRM format modifier.
    ///
    /// Linear and non-linear allocations are never in the same `VkDeviceMemory` at the
    /// same time: a block that holds allocations takes only allocations of their kind.
    /// An empty block that the allocator keeps (see
    /// [`Allocator::free`](crate::Allocator::free)) takes either kind, so one block can
    /// hold linear allocations at one time and non-linear ones later. Resources of a
    /// freed allocation are not used any more, so this keeps the resources in use out of
    /// each other's `bufferImageGranularity` pages. Binding a resource of the other kind
    /// to the allocation breaks that; see the safety section of
    /// [`Allocator::allocate`](crate::Allocator::allocate).
    pub linear: bool,
    /// Flags for `VkMemoryAllocateFlagsInfo`, chained to the `vkAllocateMemory` call
    /// when not empty. A buffer created with
    /// [`vk::BufferUsageFlags::SHADER_DEVICE_ADDRESS`] or
    /// [`vk::BufferUsageFlags::DESCRIPTOR_HEAP_EXT`] needs
    /// [`vk::MemoryAllocateFlags::DEVICE_ADDRESS`] here, unless the allocator adds it;
    /// [`Allocator::create_buffer`](crate::Allocator::create_buffer) adds it for such a
    /// buffer.
    ///
    /// The allocator adds [`AllocatorCreateDesc::memory_allocate_flags`][added] to these
    /// flags. What is said here and in [`Allocator::allocate`](crate::Allocator::allocate)
    /// of the flags of an allocation applies to that union.
    ///
    /// The `deviceMask` of the chained structure is always 0, so
    /// [`vk::MemoryAllocateFlags::DEVICE_MASK`] is refused with
    /// [`AllocationError::InvalidAllocationCreateDesc`](crate::AllocationError::InvalidAllocationCreateDesc):
    /// Vulkan requires a `deviceMask` other than 0 when it is set. Memory on chosen
    /// physical devices of a logical device that represents more than one physical
    /// device is allocated with `vkAllocateMemory` directly (see the
    /// [crate documentation](crate#what-the-allocator-does-and-does-not-do)).
    ///
    /// Allocations with different flags never share a block. With
    /// [`vk::MemoryAllocateFlags::ZERO_INITIALIZE_EXT`], the allocation gets a
    /// `VkDeviceMemory` of its own of exactly `requirements.size` bytes, at offset 0,
    /// because the implementation zeroes memory only when `vkAllocateMemory` creates it,
    /// and a range of a shared block may hold the bytes of an earlier allocation. Vulkan
    /// does not allow the flag for protected memory: an allocation with it must not be
    /// made in a memory type with `PROTECTED` (see the safety section of
    /// [`Allocator::allocate`](crate::Allocator::allocate)).
    ///
    /// [added]: crate::AllocatorCreateDesc::memory_allocate_flags
    pub memory_allocate_flags: vk::MemoryAllocateFlags,
    /// Handle types the memory can be exported as (`VkExportMemoryAllocateInfo`), such
    /// as `DMA_BUF_EXT`. When not empty, the allocation gets a `VkDeviceMemory` of its
    /// own of exactly `requirements.size` bytes, at offset 0, because an exported handle
    /// refers to the whole memory object. A handle type that
    /// `vkGetPhysicalDeviceExternalBufferProperties` or
    /// `vkGetPhysicalDeviceImageFormatProperties2` reports with
    /// `VK_EXTERNAL_MEMORY_FEATURE_DEDICATED_ONLY_BIT` for the resource also needs
    /// [`AllocationCreateDesc::allocation_scheme`] to name the resource (VUID
    /// `VkMemoryAllocateInfo-pNext-00639`), also when `VkMemoryDedicatedRequirements`
    /// asks for no dedicated allocation.
    ///
    /// [`Allocator::create_buffer`](crate::Allocator::create_buffer) and
    /// [`Allocator::create_image`](crate::Allocator::create_image) set them to the handle
    /// types of the `VkExternalMemoryBufferCreateInfo` or
    /// `VkExternalMemoryImageCreateInfo` that the resource was created with.
    pub export_handle_types: vk::ExternalMemoryHandleTypeFlags,
    /// Whether the allocation is suballocated or gets dedicated memory.
    ///
    /// [`Allocator::create_buffer`](crate::Allocator::create_buffer) and
    /// [`Allocator::create_image`](crate::Allocator::create_image) ask for dedicated
    /// memory when `VkMemoryDedicatedRequirements` says that the resource requires or
    /// prefers it, and for every resource that can be exported.
    pub allocation_scheme: AllocationScheme,
    /// Whether [`Allocator::allocate`](crate::Allocator::allocate) maps the allocation
    /// before it returns it, if its memory type is `HOST_VISIBLE`.
    ///
    /// The allocation then stays mapped until it is freed, as
    /// [`Allocator::map_persistent`](crate::Allocator::map_persistent) maps it.
    /// [`Allocation::mapped_ptr`], [`Allocation::mapped_slice`] and
    /// [`Allocation::mapped_slice_mut`] give its bytes without borrowing the allocator.
    /// The memory of [`MemoryLocation::CpuToGpu`] and [`MemoryLocation::GpuToCpu`] is
    /// always `HOST_VISIBLE`, so their allocations are always mapped.
    ///
    /// For a memory type that is not `HOST_VISIBLE`, which [`MemoryLocation::GpuOnly`]
    /// and a [`MemoryLocation::Custom`] location that does not require the flag can give,
    /// `true` is ignored: the allocation is returned unmapped, without a `vkMapMemory`
    /// call, and [`Allocation::mapped_ptr`] is `None`. So `true` asks for the memory to be
    /// mapped if it can be. If mapping fails, the allocation is freed and the error is
    /// returned (see the errors of [`Allocator::allocate`](crate::Allocator::allocate)).
    ///
    /// [`AllocationCreateDesc::new`] sets this to `true` for a location whose memory is
    /// always `HOST_VISIBLE`: [`MemoryLocation::CpuToGpu`], [`MemoryLocation::GpuToCpu`]
    /// and a [`MemoryLocation::Custom`] location whose `required` flags contain
    /// `HOST_VISIBLE`. It sets it to `false` for [`MemoryLocation::GpuOnly`] and for a
    /// [`MemoryLocation::Custom`] location that does not require the flag, so memory that
    /// such a location happens to place in a `HOST_VISIBLE` type takes no host address
    /// space unless this is set to `true`.
    ///
    /// Set it to `false` for memory that must not be mapped: on a logical device that
    /// represents more than one physical device, memory of a heap with
    /// `VK_MEMORY_HEAP_MULTI_INSTANCE_BIT` (see the [crate documentation](crate#mapping)).
    pub mapped: bool,
}

impl<'a> AllocationCreateDesc<'a> {
    /// Describes an allocation of `requirements` in `location`, for a linear resource if
    /// `linear` is `true` (see [`AllocationCreateDesc::linear`]).
    ///
    /// The other fields are set to: [`AllocationCreateDesc::name`] `None`, empty
    /// [`AllocationCreateDesc::memory_allocate_flags`], empty
    /// [`AllocationCreateDesc::export_handle_types`], and
    /// [`AllocationCreateDesc::allocation_scheme`]
    /// [`AllocationScheme::GpuAllocatorManaged`], and [`AllocationCreateDesc::mapped`]
    /// `true` if the memory of `location` is always `HOST_VISIBLE` and `false` if it is
    /// not. Such an allocation is placed in a shared block unless the allocator adds
    /// [`vk::MemoryAllocateFlags::ZERO_INITIALIZE_EXT`] to its flags (see
    /// [`AllocationCreateDesc::memory_allocate_flags`]).
    ///
    /// The memory is always `HOST_VISIBLE` for [`MemoryLocation::CpuToGpu`],
    /// [`MemoryLocation::GpuToCpu`] and a [`MemoryLocation::Custom`] location whose
    /// `required` flags contain `HOST_VISIBLE`. An allocation described for one of them
    /// is returned mapped and stays mapped until it is freed, so
    /// [`Allocation::mapped_slice`] and [`Allocation::mapped_slice_mut`] give its bytes.
    /// An allocation described for [`MemoryLocation::GpuOnly`] or for a
    /// [`MemoryLocation::Custom`] location that does not require `HOST_VISIBLE` is not
    /// mapped, also when its memory type is `HOST_VISIBLE`. Change
    /// [`AllocationCreateDesc::mapped`] to choose otherwise.
    ///
    /// ```
    /// use vulkan::vk;
    /// use vulkan_alloc::{AllocationCreateDesc, MemoryLocation};
    ///
    /// let requirements = vk::MemoryRequirements {
    ///     size: 256,
    ///     alignment: 16,
    ///     memory_type_bits: !0,
    /// };
    /// assert!(AllocationCreateDesc::new(requirements, MemoryLocation::CpuToGpu, true).mapped);
    /// assert!(AllocationCreateDesc::new(requirements, MemoryLocation::GpuToCpu, true).mapped);
    /// assert!(!AllocationCreateDesc::new(requirements, MemoryLocation::GpuOnly, true).mapped);
    /// ```
    pub const fn new(
        requirements: vk::MemoryRequirements,
        location: MemoryLocation,
        linear: bool,
    ) -> Self {
        Self {
            name: None,
            requirements,
            location,
            linear,
            memory_allocate_flags: vk::MemoryAllocateFlags::empty(),
            export_handle_types: vk::ExternalMemoryHandleTypeFlags::empty(),
            allocation_scheme: AllocationScheme::GpuAllocatorManaged,
            mapped: location.requires_host_visible(),
        }
    }
}

impl fmt::Debug for AllocationCreateDesc<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AllocationCreateDesc")
            .field("name", &self.name)
            .field("requirements.size", &self.requirements.size)
            .field("requirements.alignment", &self.requirements.alignment)
            .field(
                "requirements.memory_type_bits",
                &self.requirements.memory_type_bits,
            )
            .field("location", &self.location)
            .field("linear", &self.linear)
            .field("memory_allocate_flags", &self.memory_allocate_flags)
            .field("export_handle_types", &self.export_handle_types)
            .field("allocation_scheme", &self.allocation_scheme)
            .field("mapped", &self.mapped)
            .finish()
    }
}

/// Whether an allocation is cut out of a shared block or gets a `VkDeviceMemory` of its
/// own.
#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub enum AllocationScheme {
    /// The allocation is placed in a block shared with other allocations, unless
    /// [`AllocationCreateDesc::export_handle_types`] is not empty or the flags of the
    /// allocation ([`AllocationCreateDesc::memory_allocate_flags`] together with those
    /// the allocator adds) contain [`vk::MemoryAllocateFlags::ZERO_INITIALIZE_EXT`].
    GpuAllocatorManaged,
    /// The allocation gets a `VkDeviceMemory` of its own of exactly
    /// `requirements.size` bytes, at offset 0, allocated with a
    /// `VkMemoryDedicatedAllocateInfo` that names this buffer. Use it when
    /// `VkMemoryDedicatedRequirements` asks for a dedicated allocation, and bind only
    /// this buffer to the allocation.
    /// [`Allocator::create_buffer`](crate::Allocator::create_buffer) queries
    /// `VkMemoryDedicatedRequirements` and uses this scheme by itself, also for every
    /// buffer that can be exported.
    DedicatedBuffer(vk::Buffer),
    /// Like [`AllocationScheme::DedicatedBuffer`], for this image.
    DedicatedImage(vk::Image),
}

/// A range of device memory returned by
/// [`Allocator::allocate`](crate::Allocator::allocate).
///
/// Bind a resource to [`Allocation::memory`] at [`Allocation::offset`]. An allocation
/// is not [`Clone`]; pass it to [`Allocator::free`](crate::Allocator::free) once the
/// device no longer uses it. It has no destructor, so dropping it without freeing it
/// leaks its range (see the [crate documentation](crate#leaks)).
///
/// Two values are equal when they are the same allocation and give the same
/// [`Allocation::mapped_ptr`], so an allocation is not equal to what it was before
/// [`Allocator::map_persistent`](crate::Allocator::map_persistent) mapped it.
#[derive(Debug, PartialEq, Eq)]
pub struct Allocation {
    pub(crate) memory_type_index: u32,
    pub(crate) memory_properties: vk::MemoryPropertyFlags,
    pub(crate) dedicated: bool,
    pub(crate) block_index: usize,
    pub(crate) allocation_id: u64,
    pub(crate) resource_class: AllocationResourceClass,
    pub(crate) memory: vk::DeviceMemory,
    pub(crate) offset: u64,
    pub(crate) size: u64,
    pub(crate) mapped_ptr: Option<HostPointer>,
}

#[derive(Debug, Copy, Clone, PartialEq, Eq)]
pub(crate) struct HostPointer(pub(crate) NonNull<u8>);

unsafe impl Send for HostPointer {}

unsafe impl Sync for HostPointer {}

impl Allocation {
    /// The `VkDeviceMemory` that holds the range. Other allocations may share it unless
    /// this one is dedicated, exportable or zero-initialized
    /// ([`vk::MemoryAllocateFlags::ZERO_INITIALIZE_EXT`]), which
    /// [`Allocation::is_dedicated`] tells.
    pub fn memory(&self) -> vk::DeviceMemory {
        self.memory
    }

    /// The byte offset of the range in [`Allocation::memory`]. It is a multiple of the
    /// alignment of the requirements the allocation was made with.
    pub fn offset(&self) -> u64 {
        self.offset
    }

    /// The size of the range in bytes, at least the requested size
    /// (`requirements.size`).
    ///
    /// In a shared block, when fewer than 256 free bytes would be left right after the
    /// requested size, those bytes are added to the range, so the size is at most the
    /// requested size plus 255. In a shared block of 256 bytes or less, for example the
    /// first block of a memory type whose shared block size (see
    /// [`AllocatorCreateDesc::block_size`](crate::AllocatorCreateDesc::block_size)) is
    /// 2 KiB or less, a request of 1 byte takes the whole block. An allocation with a
    /// `VkDeviceMemory` of its own (dedicated, exportable or zero-initialized) has
    /// exactly the requested size. Padding before the range that aligns
    /// [`Allocation::offset`] is not part of the range, however small it is: it stays a
    /// free gap left by alignment, which other allocations can use (see
    /// [`AllocatorStats::free_bytes`](crate::AllocatorStats::free_bytes)).
    pub fn size(&self) -> u64 {
        self.size
    }

    /// The index of the memory type of [`Allocation::memory`] in
    /// [`vk::PhysicalDeviceMemoryProperties::memory_types`].
    pub fn memory_type_index(&self) -> u32 {
        self.memory_type_index
    }

    /// The property flags of the memory type of [`Allocation::memory`], the
    /// `property_flags` of the entry [`Allocation::memory_type_index`] of
    /// [`AllocatorCreateDesc::memory_properties`](crate::AllocatorCreateDesc::memory_properties).
    ///
    /// They tell what the location gave, since a location that only prefers a flag can
    /// give memory without it. `HOST_VISIBLE` tells whether the allocation can be mapped.
    /// `HOST_COHERENT` tells whether mapped writes and reads need
    /// [`Allocator::flush_allocation`](crate::Allocator::flush_allocation) and
    /// [`Allocator::invalidate_allocation`](crate::Allocator::invalidate_allocation); both
    /// do nothing for memory with it, so they can be called without checking.
    /// `HOST_COHERENT` is always set for allocations made with [`MemoryLocation::CpuToGpu`]
    /// and [`MemoryLocation::GpuToCpu`]; [`MemoryLocation::GpuOnly`] and a
    /// [`MemoryLocation::Custom`] location that does not require `HOST_COHERENT` can give
    /// host-visible memory without it.
    pub fn memory_properties(&self) -> vk::MemoryPropertyFlags {
        self.memory_properties
    }

    /// Whether the allocation was given a `VkDeviceMemory` of its own because of how it
    /// was requested: it was made with [`AllocationScheme::DedicatedBuffer`] or
    /// [`AllocationScheme::DedicatedImage`], with
    /// [`AllocationCreateDesc::export_handle_types`] that are not empty, or with
    /// [`vk::MemoryAllocateFlags::ZERO_INITIALIZE_EXT`] in
    /// [`AllocationCreateDesc::memory_allocate_flags`] or in the flags the allocator
    /// adds ([`AllocatorCreateDesc::memory_allocate_flags`][added]). Such an allocation
    /// has offset 0 and exactly the requested size, and no other allocation is placed in
    /// its memory.
    /// This is the value of
    /// [`MemoryBlockSnapshot::dedicated`](crate::MemoryBlockSnapshot::dedicated) for the
    /// block that holds the allocation.
    ///
    /// `false` for every other allocation, also for one larger than half the shared block
    /// size (see [`AllocatorCreateDesc::block_size`](crate::AllocatorCreateDesc::block_size))
    /// that got a block of its own size: that block is a shared block, which holds no other
    /// allocation only because the allocation fills it.
    ///
    /// [added]: crate::AllocatorCreateDesc::memory_allocate_flags
    pub fn is_dedicated(&self) -> bool {
        self.dedicated
    }

    /// A pointer to the first byte of the allocation if it is persistently mapped: made
    /// with [`AllocationCreateDesc::mapped`] in `HOST_VISIBLE` memory, or passed to
    /// [`Allocator::map_persistent`](crate::Allocator::map_persistent). `None` otherwise;
    /// [`Allocator::map_memory`](crate::Allocator::map_memory) and
    /// [`Allocator::map`](crate::Allocator::map) do not set it.
    ///
    /// The pointer covers the [`Allocation::size`] bytes of the allocation and stays
    /// valid until the allocation is freed. [`Allocator::free`](crate::Allocator::free)
    /// takes the allocation, so no pointer can be taken from it afterwards, but after
    /// [`Allocator::free_all`](crate::Allocator::free_all) or after the allocator is
    /// dropped, the allocation still returns the pointer, which must not be used any
    /// more. Host access through it must follow Vulkan's rules for host access to device
    /// memory: it must not race with device access or with other host access to the same
    /// bytes.
    pub fn mapped_ptr(&self) -> Option<NonNull<u8>> {
        self.mapped_ptr.map(|pointer| pointer.0)
    }

    /// The [`Allocation::size`] bytes of a persistently mapped allocation (see
    /// [`Allocation::mapped_ptr`]), or `None` if it is not persistently mapped or is
    /// larger than [`isize::MAX`] bytes, which no slice can cover.
    ///
    /// # Safety
    ///
    /// - The pointer of [`Allocation::mapped_ptr`] must be valid for as long as the slice
    ///   is in use: [`Allocator::free_all`](crate::Allocator::free_all) must not be called
    ///   on the allocator that made the allocation, and that allocator must not be
    ///   dropped, from the time the allocation was made until the slice is no longer
    ///   used. The slice borrows the allocation, not the allocator, so the compiler does
    ///   not prevent either.
    /// - While the slice is in use, neither the device nor any other host pointer may
    ///   write these bytes.
    pub unsafe fn mapped_slice(&self) -> Option<&[u8]> {
        let len = self.slice_len()?;
        let pointer = self.mapped_ptr()?;
        Some(unsafe { std::slice::from_raw_parts(pointer.as_ptr(), len) })
    }

    /// The [`Allocation::size`] bytes of a persistently mapped allocation, writable, or
    /// `None` as for [`Allocation::mapped_slice`].
    ///
    /// # Safety
    ///
    /// - The pointer of [`Allocation::mapped_ptr`] must be valid for as long as the slice
    ///   is in use: [`Allocator::free_all`](crate::Allocator::free_all) must not be called
    ///   on the allocator that made the allocation, and that allocator must not be
    ///   dropped, from the time the allocation was made until the slice is no longer
    ///   used. The slice borrows the allocation, not the allocator, so the compiler does
    ///   not prevent either.
    /// - While the slice is in use, neither the device nor any other host pointer may
    ///   read or write these bytes.
    pub unsafe fn mapped_slice_mut(&mut self) -> Option<&mut [u8]> {
        let len = self.slice_len()?;
        let pointer = self.mapped_ptr()?;
        Some(unsafe { std::slice::from_raw_parts_mut(pointer.as_ptr(), len) })
    }

    fn slice_len(&self) -> Option<usize> {
        usize::try_from(self.size)
            .ok()
            .filter(|&len| isize::try_from(len).is_ok())
    }
}

/// The kind of resource a block holds, as reported by
/// [`MemoryBlockSnapshot::resource_class`](crate::MemoryBlockSnapshot::resource_class).
///
/// Allocations of different classes are never in the same `VkDeviceMemory` at the same
/// time: while a block holds allocations, it takes only allocations of their class. An
/// empty block that the allocator keeps takes the class of the next allocation placed
/// in it. So the `bufferImageGranularity` limit, which applies between a linear and a
/// non-linear resource in the same memory object, never applies between two live
/// allocations whose [`AllocationCreateDesc::linear`] was stated correctly.
#[derive(Debug, Copy, Clone, PartialEq, Eq, Hash)]
pub enum AllocationResourceClass {
    /// Allocations made with [`AllocationCreateDesc::linear`] set to `true`.
    Linear,
    /// Allocations made with [`AllocationCreateDesc::linear`] set to `false`.
    Optimal,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_description_states_its_arguments_and_asks_for_shared_memory_without_extras() {
        let requirements = vk::MemoryRequirements {
            size: 4096,
            alignment: 256,
            memory_type_bits: 0b1010,
        };
        let location = MemoryLocation::custom(
            vk::MemoryPropertyFlags::HOST_VISIBLE,
            vk::MemoryPropertyFlags::HOST_CACHED,
        );
        for linear in [true, false] {
            let desc = AllocationCreateDesc::new(requirements, location, linear);
            assert_eq!(desc.name, None, "name");
            assert_eq!(desc.requirements.size, 4096, "requirements.size");
            assert_eq!(desc.requirements.alignment, 256, "requirements.alignment");
            assert_eq!(
                desc.requirements.memory_type_bits, 0b1010,
                "requirements.memory_type_bits"
            );
            assert_eq!(desc.location, location, "location");
            assert_eq!(desc.linear, linear, "linear");
            assert_eq!(
                desc.memory_allocate_flags,
                vk::MemoryAllocateFlags::empty(),
                "memory_allocate_flags"
            );
            assert_eq!(
                desc.export_handle_types,
                vk::ExternalMemoryHandleTypeFlags::empty(),
                "export_handle_types"
            );
            assert_eq!(
                desc.allocation_scheme,
                AllocationScheme::GpuAllocatorManaged,
                "allocation_scheme"
            );
            assert!(
                desc.mapped,
                "mapped, for a location that requires HOST_VISIBLE"
            );
            let unmapped = AllocationCreateDesc::new(
                requirements,
                MemoryLocation::custom(
                    vk::MemoryPropertyFlags::HOST_CACHED,
                    vk::MemoryPropertyFlags::HOST_VISIBLE,
                ),
                linear,
            );
            assert!(
                !unmapped.mapped,
                "mapped, for a location that only prefers HOST_VISIBLE"
            );
        }
    }

    #[test]
    fn a_new_description_can_be_made_in_a_constant() {
        const DESC: AllocationCreateDesc<'static> = AllocationCreateDesc::new(
            vk::MemoryRequirements {
                size: 64,
                alignment: 16,
                memory_type_bits: 1,
            },
            MemoryLocation::GpuOnly,
            true,
        );
        assert_eq!(DESC.requirements.size, 64);
        assert_eq!(DESC.location, MemoryLocation::GpuOnly);

        const HOST_VISIBLE: [AllocationCreateDesc<'static>; 3] = [
            AllocationCreateDesc::new(DESC.requirements, MemoryLocation::CpuToGpu, true),
            AllocationCreateDesc::new(DESC.requirements, MemoryLocation::GpuToCpu, true),
            AllocationCreateDesc::new(
                DESC.requirements,
                MemoryLocation::custom(
                    vk::MemoryPropertyFlags::HOST_VISIBLE,
                    vk::MemoryPropertyFlags::empty(),
                ),
                true,
            ),
        ];
        const MAPPED: [bool; 4] = [
            DESC.mapped,
            HOST_VISIBLE[0].mapped,
            HOST_VISIBLE[1].mapped,
            HOST_VISIBLE[2].mapped,
        ];
        assert_eq!(MAPPED, [false, true, true, true]);
    }
}
