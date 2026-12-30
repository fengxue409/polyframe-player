//! pf-subtitle：字幕领域模型 / OpenSubtitles 客户端 / 编码检测转 UTF-8（纯逻辑，可单测）

pub mod encoding;
pub mod model;
pub mod opensubtitles;

pub use encoding::decode_to_utf8;
pub use model::{SubtitleCandidate, SubtitleDownload, SubtitleSearchQuery};
pub use opensubtitles::{OpenSubtitlesClient, SubtitleError};
