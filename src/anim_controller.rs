//! 30-Hz animation scheduler with separate audio, face and action queues.
use crate::{
    Error, Result,
    anim::{MAX_CLIP_MS, MAX_CLIP_PACKETS, PreprocessedClip},
    image,
    procedural_face::FaceGenerator,
    protocol::*,
};
use std::collections::{BTreeMap, VecDeque};
/// Frames kept queued on the robot ahead of playback.
pub const LEAD_FRAMES: i64 = 7;
/// Bytes of frames that may wait on the robot. Its buffer holds about 8 KB (ten frames of sound) and what does not
/// fit is discarded, never to be counted as played. The frame lead alone does not keep within it, as the reports of
/// the robot arrive late.
pub const BUFFER_BYTES: i64 = 6000;
/// A frame held for lack of room is sent after this many seconds without the robot playing anything: the bytes
/// counted as waiting on it were lost.
pub const STALL_TIMEOUT: f64 = 0.5;
/// Extra lead tolerated before slowing down, to absorb clock drift.
const LEAD_SLACK: i64 = 3;
#[derive(Debug, Clone, Default)]
pub struct AnimationFrame {
    pub audio: Option<Packet>,
    pub image: Option<Packet>,
    pub actions: Vec<Packet>,
}
/// A run of frames without content, or one frame with some.
enum Run<T> {
    Empty(usize),
    Item(T),
}
/// One entry per animation frame. Frames without content are counted instead of stored, so the memory used
/// depends on the number of keyframes and not on the duration of the animation.
struct FrameQueue<T>(VecDeque<Run<T>>);
impl<T> FrameQueue<T> {
    fn push(&mut self, item: T) {
        self.0.push_back(Run::Item(item));
    }
    fn push_empty(&mut self, count: usize) {
        match self.0.back_mut() {
            _ if count == 0 => {}
            Some(Run::Empty(n)) => *n = n.saturating_add(count),
            _ => self.0.push_back(Run::Empty(count)),
        }
    }
    /// The content of the next frame, if it has some.
    fn front(&self) -> Option<&T> {
        match self.0.front() {
            Some(Run::Item(item)) => Some(item),
            _ => None,
        }
    }
    /// Advance by one frame and return its content, if it had some.
    fn pop(&mut self) -> Option<T> {
        if let Some(Run::Empty(n)) = self.0.front_mut() {
            if *n > 1 {
                *n -= 1;
                return None;
            }
        }
        match self.0.pop_front() {
            Some(Run::Item(item)) => Some(item),
            _ => None,
        }
    }
    fn clear(&mut self) {
        self.0.clear();
    }
}
pub struct AnimationController {
    pub enabled: bool,
    pub procedural_face_enabled: bool,
    pub playing_animation: bool,
    pub streaming_animation: bool,
    pub playing_audio: bool,
    pub image_displayed: bool,
    pub frames_sent: i64,
    pub animation_completed: bool,
    pub audio_completed: bool,
    audio: FrameQueue<Packet>,
    images: FrameQueue<Packet>,
    actions: FrameQueue<Vec<Packet>>,
    last_image: Packet,
    face: FaceGenerator,
    played_base: Option<i64>,
    played: Option<i64>,
    bytes_sent: i64,
    bytes_played: Option<i64>,
    bytes_base: Option<i64>,
    progressed: bool,
    progress_at: f64,
    end_frame: Option<i64>,
    completed_by_count: bool,
    next_frame: f64,
    next_id: u8,
}
impl Default for AnimationController {
    fn default() -> Self {
        Self {
            enabled: false,
            procedural_face_enabled: false,
            playing_animation: false,
            streaming_animation: false,
            playing_audio: false,
            image_displayed: false,
            frames_sent: 0,
            animation_completed: false,
            audio_completed: false,
            audio: FrameQueue(VecDeque::new()),
            images: FrameQueue(VecDeque::new()),
            actions: FrameQueue(VecDeque::new()),
            last_image: DisplayImage {
                image: vec![63, 63],
            }
            .to_packet()
            .unwrap(),
            face: FaceGenerator::default(),
            played_base: None,
            played: None,
            bytes_sent: 0,
            bytes_played: None,
            bytes_base: None,
            progressed: false,
            progress_at: 0.,
            end_frame: None,
            completed_by_count: false,
            next_frame: 0.,
            next_id: 1,
        }
    }
}
impl AnimationController {
    pub fn lead(&self) -> Option<i64> {
        Some(self.frames_sent - (self.played? - self.played_base?))
    }
    /// Bytes of frames sent but not yet played by the robot, or `None` before the first report.
    pub fn bytes_pending(&self) -> Option<i64> {
        Some(self.bytes_sent - (self.bytes_played? - self.bytes_base?))
    }
    /// The room that a packet of a frame takes on the robot: its ID and its payload.
    fn size(packet: &Packet) -> i64 {
        packet.payload.len() as i64 + 1
    }
    /// Whether the next frame, if it carries sound, fits in the buffer of the robot.
    fn has_room_for_next_frame(&mut self, now: f64) -> bool {
        let Some(audio) = self.audio.front().filter(|p| p.id == OutputAudio::ID) else {
            return true;
        };
        let Some(pending) = self.bytes_pending() else {
            return true;
        };
        let image = self.images.front();
        let size = Self::size(audio) + Self::size(image.unwrap_or(&self.last_image));
        if pending + size <= BUFFER_BYTES {
            return true;
        }
        if now - self.progress_at < STALL_TIMEOUT {
            return false;
        }
        self.bytes_base = self.bytes_played.map(|played| played - self.bytes_sent);
        true
    }
    pub fn frame_sleeps(&self) -> u32 {
        if self.streaming_animation {
            return 1;
        }
        match self.lead() {
            Some(n) if n < LEAD_FRAMES => 0,
            Some(n) if n > LEAD_FRAMES + LEAD_SLACK => 2,
            _ => 1,
        }
    }
    fn finish(&mut self) {
        self.playing_animation = false;
        self.animation_completed = true;
        self.last_image = DisplayImage {
            image: vec![63, 63],
        }
        .to_packet()
        .unwrap();
    }
    pub fn observe(&mut self, p: &Packet) {
        if let Ok(state) = p.parse::<AnimationState>() {
            let played = state.num_audio_frames_played as i64;
            if self.played_base.is_none() {
                self.played_base = Some(played - self.frames_sent);
            }
            self.played = Some(played);
            let bytes = state.num_anim_bytes_played as i64;
            self.progressed |= self.bytes_played != Some(bytes);
            self.bytes_played = Some(bytes);
            self.bytes_base.get_or_insert(bytes - self.bytes_sent);
            if self.end_frame.is_some_and(|end| {
                self.lead()
                    .is_some_and(|lead| lead <= self.frames_sent - end)
            }) {
                self.end_frame = None;
                self.completed_by_count = true;
                self.finish();
            }
        }
        if p.id == AnimationStarted::ID {
            self.playing_animation = true;
        }
        if p.id == AnimationEnded::ID && !self.streaming_animation {
            self.end_frame = None;
            if self.completed_by_count {
                self.completed_by_count = false;
            } else {
                self.finish();
            }
        }
    }
    pub fn play_audio(&mut self, packets: Vec<OutputAudio>) -> Result<()> {
        for p in packets {
            self.audio.push(p.to_packet()?);
        }
        self.enabled = true;
        Ok(())
    }
    pub fn display_image(&mut self, image: DisplayImage) -> Result<()> {
        self.last_image = image.to_packet()?;
        self.image_displayed = true;
        Ok(())
    }
    pub fn clear_screen(&mut self) {
        self.image_displayed = false;
        self.last_image = DisplayImage {
            image: vec![63, 63],
        }
        .to_packet()
        .unwrap();
    }
    pub fn cancel(&mut self) -> Result<Vec<Packet>> {
        self.actions.clear();
        self.images.clear();
        self.audio.clear();
        self.playing_animation = false;
        self.streaming_animation = false;
        self.end_frame = None;
        let end = EndAnimation::default().to_packet()?;
        self.bytes_sent += Self::size(&end);
        Ok(vec![end, StopAllMotors::default().to_packet()?])
    }
    /// Queue the frames of a clip. A clip longer than five minutes, or with too many packets, is rejected
    /// without changing the queue.
    pub fn enqueue(&mut self, clip: &PreprocessedClip) -> Result<u8> {
        let start = clip.keyframes.keys().next().copied().unwrap_or(0);
        let end = clip.keyframes.keys().next_back().copied().unwrap_or(0);
        let count = clip
            .keyframes
            .values()
            .fold(0usize, |n, packets| n.saturating_add(packets.len()));
        if end - start > MAX_CLIP_MS || count > MAX_CLIP_PACKETS {
            return Err(Error::LengthOverflow);
        }
        let mut frames = BTreeMap::<usize, AnimationFrame>::new();
        for (at, packets) in &clip.keyframes {
            let index = ((*at - start) as f64 * 30. / 1000.).round_ties_even() as usize;
            let frame = frames.entry(index).or_default();
            for p in packets {
                if p.id == OutputAudio::ID {
                    frame.audio = Some(p.clone());
                } else if p.id == DisplayImage::ID {
                    frame.image = Some(p.clone());
                } else {
                    frame
                        .actions
                        .retain(|old| old.kind != p.kind || old.id != p.id);
                    frame.actions.push(p.clone());
                }
            }
        }
        let id = self.next_id;
        let begin = StartAnimation { anim_id: id }.to_packet()?;
        let finish = EndAnimation::default().to_packet()?;
        self.enabled = true;
        self.next_id = self.next_id % 255 + 1;
        self.audio.push_empty(1);
        self.images.push_empty(1);
        self.actions.push(vec![begin]);
        let mut next = 0;
        for (index, frame) in frames {
            let gap = index - next;
            self.audio.push_empty(gap);
            self.images.push_empty(gap);
            self.actions.push_empty(gap);
            match frame.audio {
                Some(audio) => self.audio.push(audio),
                None => self.audio.push_empty(1),
            }
            match frame.image {
                Some(image) => self.images.push(image),
                None => self.images.push_empty(1),
            }
            if frame.actions.is_empty() {
                self.actions.push_empty(1);
            } else {
                self.actions.push(frame.actions);
            }
            next = index + 1;
        }
        self.audio.push_empty(1);
        self.images.push_empty(1);
        self.actions.push(vec![finish]);
        Ok(id)
    }
    pub fn tick(&mut self, now: f64) -> Result<Vec<Packet>> {
        if std::mem::take(&mut self.progressed) {
            self.progress_at = now;
        }
        if !self.enabled || now < self.next_frame || !self.has_room_for_next_frame(now) {
            return Ok(vec![]);
        }
        let audio = self.audio.pop();
        let has_audio = audio.as_ref().is_some_and(|p| p.id == OutputAudio::ID);
        if self.playing_audio && !has_audio {
            self.audio_completed = true;
        }
        self.playing_audio = has_audio;
        let mut packets = vec![audio.unwrap_or(OutputSilence::default().to_packet()?)];
        let mut picture = self.images.pop();
        if picture.is_none()
            && self.procedural_face_enabled
            && !self.playing_animation
            && !self.image_displayed
        {
            if let Some(pixels) = self.face.next_frame(&mut rand::thread_rng()) {
                picture = Some(
                    DisplayImage {
                        image: image::encode(&pixels)?,
                    }
                    .to_packet()?,
                );
            }
        }
        if let Some(image) = picture {
            self.last_image = image;
        }
        packets.push(self.last_image.clone());
        if let Some(actions) = self.actions.pop() {
            for p in actions {
                if p.id == StartAnimation::ID {
                    self.streaming_animation = true;
                    self.playing_animation = true;
                    self.completed_by_count = false;
                } else if p.id == EndAnimation::ID {
                    self.streaming_animation = false;
                    self.end_frame = Some(self.frames_sent + 1);
                }
                packets.push(p);
            }
        }
        self.frames_sent += 1;
        self.bytes_sent += packets.iter().map(Self::size).sum::<i64>();
        let periods = self.frame_sleeps();
        // Keep a fixed timeline: a late tick must not delay all the following frames. Start a new one
        // after a pause, so that no burst of frames follows.
        let base = if now - self.next_frame < 0.1 {
            self.next_frame
        } else {
            now
        };
        self.next_frame = base + periods as f64 / 30.;
        Ok(packets)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn clip(times: &[u32]) -> PreprocessedClip {
        let mut clip = PreprocessedClip::default();
        for at in times {
            clip.push(*at, AnimHead::default()).unwrap();
        }
        clip
    }

    #[test]
    fn silent_frames_are_counted_and_still_played() {
        let mut controller = AnimationController::default();
        controller.enqueue(&clip(&[0, MAX_CLIP_MS])).unwrap();
        assert!(controller.audio.0.len() < 10);
        assert!(controller.images.0.len() < 10);
        assert!(controller.actions.0.len() < 10);

        let mut controller = AnimationController::default();
        controller.enqueue(&clip(&[0, 1000])).unwrap();
        let mut heads = vec![];
        let mut ended = None;
        for i in 0..40 {
            for packet in controller.tick(i as f64).unwrap() {
                if packet.id == AnimHead::ID {
                    heads.push(i);
                } else if packet.id == EndAnimation::ID {
                    ended = Some(i);
                }
            }
        }
        // The start frame, then 31 frames for one second, then the end frame.
        assert_eq!(heads, [1, 31]);
        assert_eq!(ended, Some(32));
    }

    #[test]
    fn oversized_clips_are_rejected_without_side_effects() {
        let mut controller = AnimationController::default();
        assert!(matches!(
            controller.enqueue(&clip(&[0, u32::MAX])),
            Err(Error::LengthOverflow)
        ));
        assert!(!controller.enabled);
        assert!(controller.actions.0.is_empty());
        assert_eq!(controller.enqueue(&clip(&[0, 60_000])).unwrap(), 1);
    }
}
