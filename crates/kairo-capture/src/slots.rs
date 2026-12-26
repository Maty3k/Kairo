// SPDX-License-Identifier: GPL-3.0-or-later
//! The textures captured frames are copied into, named by slot. The pacer shows a frame up to a
//! few ticks after it came, so a slot is written again only once nothing holds it
//! (`kairo_core::pacer`: `Pacer::held`, `SLOTS_NEEDED`).

/// A picture's size and format.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Shape {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// FP16 scRGB, for a monitor in HDR; otherwise BGRA8.
    pub hdr: bool,
}

/// The textures, made as they are needed: as many of one shape as are held at once, plus one.
#[derive(Debug)]
pub struct Slots<T> {
    slots: Vec<(u32, Shape, T)>,
    next: u32,
}

impl<T> Default for Slots<T> {
    fn default() -> Self {
        Slots {
            slots: Vec::new(),
            next: 0,
        }
    }
}

impl<T> Slots<T> {
    /// A slot of `shape` that nothing holds, made with `make` if there is none. Slots of another
    /// shape go once they aren't held any more, and a new texture always gets a new name.
    pub fn free<E>(
        &mut self,
        shape: Shape,
        held: impl Fn(u32) -> bool,
        make: impl FnOnce(Shape) -> Result<T, E>,
    ) -> Result<(u32, &T), E> {
        self.slots.retain(|(id, s, _)| *s == shape || held(*id));
        let free = |(id, s, _): &(u32, Shape, T)| *s == shape && !held(*id);
        let at = match self.slots.iter().position(free) {
            Some(at) => at,
            None => {
                self.slots.push((self.next, shape, make(shape)?));
                self.next = self.next.wrapping_add(1);
                self.slots.len() - 1
            }
        };
        let (id, _, texture) = &self.slots[at];
        Ok((*id, texture))
    }

    /// Slot `id`'s texture.
    pub fn get(&self, id: u32) -> Option<&T> {
        let slot = self.slots.iter().find(|(i, _, _)| *i == id);
        slot.map(|(_, _, texture)| texture)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use kairo_core::pacer::{Frame, Pacer, SLOTS_NEEDED};
    use kairo_core::timeline::FrameRate;

    const SMALL: Shape = Shape {
        width: 640,
        height: 360,
        hdr: false,
    };

    fn free(slots: &mut Slots<Shape>, shape: Shape, held: &[u32]) -> u32 {
        let slot = slots.free(shape, |id| held.contains(&id), Ok::<_, ()>);
        let (id, made) = slot.unwrap();
        assert_eq!(*made, shape);
        id
    }

    #[test]
    fn a_held_slot_is_never_handed_out() {
        let mut slots = Slots::default();
        assert_eq!(free(&mut slots, SMALL, &[]), 0);
        assert_eq!(free(&mut slots, SMALL, &[]), 0, "nothing holds it");
        assert_eq!(free(&mut slots, SMALL, &[0]), 1);
        assert_eq!(free(&mut slots, SMALL, &[1]), 0);
        assert_eq!(free(&mut slots, SMALL, &[0, 1]), 2);
        assert_eq!(slots.get(2), Some(&SMALL));
        assert_eq!(slots.get(3), None);
    }

    #[test]
    fn a_new_shape_gets_new_names_and_the_old_ones_stay_while_held() {
        let mut slots = Slots::default();
        for held in [&[][..], &[0], &[0, 1]] {
            free(&mut slots, SMALL, held);
        }
        let hdr = Shape { hdr: true, ..SMALL };
        assert_eq!(free(&mut slots, hdr, &[1]), 3);
        assert_eq!(slots.get(1), Some(&SMALL), "still shown");
        assert_eq!((slots.get(0), slots.get(2)), (None, None));
        assert_eq!(free(&mut slots, hdr, &[3]), 4);
        assert_eq!(slots.get(1), None);
    }

    #[test]
    fn a_failure_to_make_one_changes_nothing() {
        let mut slots = Slots::default();
        assert_eq!(
            slots.free(SMALL, |_| false, |_| Err("no memory")),
            Err("no memory")
        );
        assert_eq!(free(&mut slots, SMALL, &[]), 0);
    }

    /// With a real pacer, frames far ahead of their tick included, `SLOTS_NEEDED` are enough.
    #[test]
    fn the_pacer_never_needs_more_than_its_own_number_of_slots() {
        let mut slots = Slots::default();
        let mut pacer = Pacer::new(FrameRate::Fps60, 0, 0);
        for n in 0..1_000_i64 {
            let held: Vec<u32> = pacer.held().collect();
            let id = free(&mut slots, SMALL, &held);
            let ts_hns = n * 41_667 + (n % 7) * 90_000;
            pacer.push(Frame { ts_hns, id });
            while pacer.is_due(n * 41_667) {
                pacer.tick();
            }
            assert!(slots.slots.len() <= SLOTS_NEEDED);
        }
    }
}
