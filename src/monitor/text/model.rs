//! Both CPU backends consume the same two embedded ONNX models.
use anyhow::{ensure, Context, Result};
use windows::{
    core::{Interface, HSTRING},
    Storage::Streams::{DataWriter, InMemoryRandomAccessStream, RandomAccessStreamReference},
    Win32::System::WinRT::{
        RoInitialize, RoUninitialize,
        ML::{ILearningModelSessionOptionsNative, ILearningModelSessionOptionsNative1},
        RO_INIT_MULTITHREADED,
    },
    AI::MachineLearning::{
        LearningModel, LearningModelBinding, LearningModelDevice, LearningModelDeviceKind,
        LearningModelSession, LearningModelSessionOptions, TensorFloat,
    },
};

pub(super) struct Apartment(std::marker::PhantomData<std::rc::Rc<()>>);
impl Apartment {
    pub fn new() -> Result<Self> {
        unsafe {
            RoInitialize(RO_INIT_MULTITHREADED)?;
        }
        Ok(Self(std::marker::PhantomData))
    }
}
impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { RoUninitialize() }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Backend {
    WinMl,
    Rten,
}

impl Backend {
    fn preferred(build: Option<u32>) -> Self {
        match build {
            Some(19041..) => Self::WinMl,
            _ => Self::Rten,
        }
    }

    pub fn selected(build: Option<u32>) -> Self {
        if std::env::var_os("AUTOKEY_OCR_BACKEND").as_deref() == Some("rten".as_ref()) {
            Self::Rten
        } else {
            Self::preferred(build)
        }
    }
}

pub(super) fn threads() -> usize {
    std::thread::available_parallelism().map_or(1, |n| (n.get() / 2).clamp(1, 4))
}

pub(super) const CLASSES: usize = 18710;
const MAX_OUTPUT: usize = 8_000_000;

pub(super) enum Model {
    WinMl(WinModel),
    Rten {
        model: Box<rten::Model>,
        detector: bool,
    },
}

impl Model {
    pub fn detector(backend: Backend) -> Result<Self> {
        Self::load(
            backend,
            include_bytes!("../../../vendor/ocr/det.onnx"),
            true,
        )
        .context("加载文字定位模型失败")
    }

    pub fn reader(backend: Backend) -> Result<Self> {
        Self::load(
            backend,
            include_bytes!("../../../vendor/ocr/rec.onnx"),
            false,
        )
        .context("加载文字识别模型失败")
    }

    fn load(backend: Backend, bytes: &'static [u8], detector: bool) -> Result<Self> {
        match backend {
            Backend::WinMl => Ok(Self::WinMl(WinModel::load(bytes)?)),
            Backend::Rten => {
                // Include only operators used by the bundled graphs.
                let ops = rten::op_registry!(
                    Identity,
                    Add,
                    Cast,
                    Conv,
                    Mul,
                    Relu,
                    HardSigmoid,
                    Div,
                    Erf,
                    GlobalAveragePool,
                    Upsample,
                    ReduceMean,
                    Concat,
                    ConvTranspose,
                    MaxPool,
                    Sigmoid,
                    MatMul,
                    Transpose,
                    Slice,
                    Squeeze,
                    Reshape,
                    Sub,
                    Pow,
                    Sqrt,
                    BatchNormalization,
                    Softmax,
                    Shape,
                    AveragePool,
                    Unsqueeze
                );
                let model = rten::ModelOptions::with_ops(ops).load_static_slice(bytes)?;
                Ok(Self::Rten {
                    model: Box::new(model),
                    detector,
                })
            }
        }
    }

    pub fn run(&self, size: [usize; 2], input: &[f32], output: &mut Vec<f32>) -> Result<()> {
        match self {
            Self::WinMl(model) => model.run(size, input, output),
            Self::Rten { model, detector } => {
                let [w, h] = size;
                let view = rten::ValueView::from_shape([1, 3, h, w], input)?;
                let result = model.run_one(view.into(), None)?;
                *output = if *detector {
                    let (shape, values) = result.into_shape_vec::<f32, 4>()?;
                    ensure!(shape == [1, 1, h, w], "文字定位输出尺寸异常");
                    values
                } else {
                    let (shape, values) = result.into_shape_vec::<f32, 3>()?;
                    ensure!(
                        matches!(shape, [1, steps, CLASSES] if steps > 0),
                        "文字识别输出尺寸异常"
                    );
                    values
                };
                ensure!(
                    (1..=MAX_OUTPUT).contains(&output.len()),
                    "文字模型输出尺寸异常"
                );
                Ok(())
            }
        }
    }
}

pub(super) struct WinModel {
    session: LearningModelSession,
    input: HSTRING,
    output: HSTRING,
}
impl Drop for WinModel {
    fn drop(&mut self) {
        let _ = self.session.Close();
    }
}
impl WinModel {
    fn load(bytes: &[u8]) -> Result<Self> {
        let stream = InMemoryRandomAccessStream::new()?;
        let writer = DataWriter::CreateDataWriter(&stream)?;
        writer.WriteBytes(bytes)?;
        ensure!(
            writer.StoreAsync()?.get()? as usize == bytes.len(),
            "文字模型读取不完整"
        );
        writer.DetachStream()?;
        stream.Seek(0)?;
        let reference = RandomAccessStreamReference::CreateFromStream(&stream)?;
        let model = LearningModel::LoadFromStream(&reference)?;
        // Avoid creating one spinning worker per physical core for each
        // model. Older systems without native options can use WinML defaults.
        let session =
            Self::cpu_session(&model).or_else(|_| LearningModelSession::CreateFromModel(&model))?;
        Ok(Self {
            session,
            input: "x".into(),
            output: "fetch_name_0".into(),
        })
    }
    fn cpu_session(model: &LearningModel) -> windows::core::Result<LearningModelSession> {
        let device = LearningModelDevice::Create(LearningModelDeviceKind::Cpu)?;
        let options = LearningModelSessionOptions::new()?;
        unsafe {
            options
                .cast::<ILearningModelSessionOptionsNative>()?
                .SetIntraOpNumThreadsOverride(threads() as u32)?;
            if let Ok(native) = options.cast::<ILearningModelSessionOptionsNative1>() {
                let _ = native.SetIntraOpThreadSpinning(0);
            }
        }
        LearningModelSession::CreateFromModelOnDeviceWithSessionOptions(model, &device, &options)
    }
    pub fn run(&self, size: [usize; 2], input: &[f32], output: &mut Vec<f32>) -> Result<()> {
        let [w, h] = size;
        let binding = LearningModelBinding::CreateFromSession(&self.session)?;
        let tensor =
            TensorFloat::CreateFromShapeArrayAndDataArray(&[1, 3, h as i64, w as i64], input)?;
        binding.Bind(&self.input, &tensor)?;
        let result = self.session.Evaluate(&binding, &HSTRING::new())?;
        let data = result
            .Outputs()?
            .Lookup(&self.output)?
            .cast::<TensorFloat>()?
            .GetAsVectorView()?;
        let n = data.Size()? as usize;
        ensure!(n > 0 && n <= MAX_OUTPUT, "文字模型输出尺寸异常");
        output.resize(n, 0.);
        ensure!(data.GetMany(0, output)? as usize == n, "文字模型输出不完整");
        Ok(())
    }
}

pub(super) fn windows_build() -> Option<u32> {
    #[cfg(test)]
    if std::env::var_os("AUTOKEY_TEST_OCR_1909").is_some() {
        return Some(18363);
    }
    use winreg::{enums::HKEY_LOCAL_MACHINE, RegKey};
    RegKey::predef(HKEY_LOCAL_MACHINE)
        .open_subkey(r"SOFTWARE\Microsoft\Windows NT\CurrentVersion")
        .and_then(|key| key.get_value::<String, _>("CurrentBuildNumber"))
        .ok()
        .and_then(|s| s.parse::<u32>().ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn downlevel_or_unknown_systems_bypass_windows_ml() {
        for build in [None, Some(18362), Some(18363), Some(19040)] {
            assert_eq!(Backend::preferred(build), Backend::Rten);
        }
        for build in [19041, 26100] {
            assert_eq!(Backend::preferred(Some(build)), Backend::WinMl);
        }
    }
}
