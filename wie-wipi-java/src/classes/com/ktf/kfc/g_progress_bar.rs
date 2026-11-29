use alloc::vec;

use jvm::{ClassInstanceRef, Jvm, Result as JvmResult};
use jvm_class_proto::{JavaFieldProto, JavaMethodProto};
use jvm_types::{ClassAccessFlags, FieldAccessFlags, MethodAccessFlags};

use wie_jvm_support::{WieJavaClassProto, WieJvmContext};

// class com.ktf.kfc.GProgressBar: a progress bar component (테일즈판타지 links it). Nothing
// documents its members; they are added as titles are seen to call them. 테일즈판타지 sets the
// range and the value of one it never shows, so the bar keeps them and draws nothing.
pub struct GProgressBar;

impl GProgressBar {
    pub fn as_proto() -> WieJavaClassProto {
        WieJavaClassProto {
            name: "com/ktf/kfc/GProgressBar",
            parent_class: Some("org/kwis/msp/lwc/Component"),
            interfaces: vec![],
            methods: vec![
                JavaMethodProto::new("<init>", "()V", Self::init, MethodAccessFlags::PUBLIC),
                JavaMethodProto::new("setMaximum", "(I)Z", Self::set_maximum, MethodAccessFlags::PUBLIC),
                JavaMethodProto::new("setValue", "(I)Z", Self::set_value, MethodAccessFlags::PUBLIC),
            ],
            fields: vec![
                JavaFieldProto::new("maximum", "I", FieldAccessFlags::PRIVATE),
                JavaFieldProto::new("value", "I", FieldAccessFlags::PRIVATE),
            ],
            access_flags: ClassAccessFlags::PUBLIC,
        }
    }

    async fn init(jvm: &Jvm, _: &mut WieJvmContext, this: ClassInstanceRef<Self>) -> JvmResult<()> {
        tracing::debug!("com.ktf.kfc.GProgressBar::<init>({this:?})");

        let _: () = jvm.invoke_special(&this, "org/kwis/msp/lwc/Component", "<init>", "()V", ()).await?;

        Ok(())
    }

    async fn set_maximum(jvm: &Jvm, _: &mut WieJvmContext, mut this: ClassInstanceRef<Self>, maximum: i32) -> JvmResult<bool> {
        tracing::debug!("com.ktf.kfc.GProgressBar::setMaximum({this:?}, {maximum})");

        jvm.put_field(&mut this, "com/ktf/kfc/GProgressBar", "maximum", "I", maximum).await?;

        Ok(true)
    }

    async fn set_value(jvm: &Jvm, _: &mut WieJvmContext, mut this: ClassInstanceRef<Self>, value: i32) -> JvmResult<bool> {
        tracing::debug!("com.ktf.kfc.GProgressBar::setValue({this:?}, {value})");

        jvm.put_field(&mut this, "com/ktf/kfc/GProgressBar", "value", "I", value).await?;

        Ok(true)
    }
}
