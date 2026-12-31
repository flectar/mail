use async_trait::async_trait;
use flectar_mail::flectar_mail_core::{
    error::{CoreError, Result},
    models::Provider,
    oauth::redirect::{
        AppRedirects, Delivered, OAuthRedirectBroker, OAuthRedirectSession, PlatformAuthorization,
    },
};
use jni::{
    JNIEnv, JavaVM,
    objects::{GlobalRef, JClass, JObject, JString, JValue},
    sys::{JNI_FALSE, JNI_TRUE, jlong},
};
use std::{
    collections::HashMap,
    path::Path,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicI64, Ordering},
    },
    time::Duration,
};
use tokio::sync::oneshot;

const MICROSOFT_SCHEME: &str = "msauth";
const MICROSOFT_HOST: &str = "com.flectar.mail";

struct BrokerState {
    redirects: AppRedirects,
    pending_google: Mutex<HashMap<i64, oneshot::Sender<Result<PlatformAuthorization>>>>,
    /// The visible activity, which interactive sign-in needs. `None` once it
    /// has ended, or in a process started without it.
    activity: Mutex<Option<GlobalRef>>,
    /// The Application, for authorization without the activity.
    context: GlobalRef,
    vm: JavaVM,
    next_request: AtomicI64,
}

pub(super) struct AndroidOAuthBroker {
    state: Arc<BrokerState>,
}

static BROKER: OnceLock<Arc<AndroidOAuthBroker>> = OnceLock::new();

impl AndroidOAuthBroker {
    pub(super) fn global(
        app: &slint::android::AndroidApp,
        private_root: &Path,
    ) -> Result<Arc<Self>> {
        // SAFETY: Android owns this process-wide VM pointer for the lifetime of
        // the process. JavaVM is a non-owning handle.
        let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr().cast()) }
            .map_err(|error| CoreError::Other(format!("Android Java VM: {error}")))?;
        let mut env = vm
            .attach_current_thread()
            .map_err(|error| CoreError::Other(format!("attach Android UI thread: {error}")))?;
        // SAFETY: Android keeps the Activity reference valid during this call;
        // new_global_ref promotes it before the borrowed JObject is dropped.
        let activity = unsafe { JObject::from_raw(app.activity_as_ptr().cast()) };
        let retained = env
            .new_global_ref(&activity)
            .map_err(|error| CoreError::Other(format!("retain Android Activity: {error}")))?;

        if let Some(broker) = BROKER.get() {
            *broker
                .state
                .activity
                .lock()
                .map_err(|_| CoreError::Other("OAuth Activity lock is unavailable".into()))? =
                Some(retained);
            return Ok(broker.clone());
        }
        let context = application_context(&mut env, &activity)?;
        drop(env);
        Self::install(vm, context, Some(retained), private_root)
    }

    /// The broker for a process that runs without the activity, such as a
    /// check for new mail in the background: it refreshes tokens, and leaves
    /// signing in to the app. `context` is any Context of the app.
    pub(super) fn background(
        vm: JavaVM,
        context: &JObject,
        private_root: &Path,
    ) -> Result<Arc<Self>> {
        if let Some(broker) = BROKER.get() {
            return Ok(broker.clone());
        }
        let mut env = vm
            .attach_current_thread()
            .map_err(|error| CoreError::Other(format!("attach Android thread: {error}")))?;
        let context = application_context(&mut env, context)?;
        drop(env);
        Self::install(vm, context, None, private_root)
    }

    fn install(
        vm: JavaVM,
        context: GlobalRef,
        activity: Option<GlobalRef>,
        private_root: &Path,
    ) -> Result<Arc<Self>> {
        let broker = Arc::new(Self {
            state: Arc::new(BrokerState {
                redirects: AppRedirects::new(private_root.join("oauth/pending.json")),
                pending_google: Mutex::new(HashMap::new()),
                activity: Mutex::new(activity),
                context,
                vm,
                next_request: AtomicI64::new(1),
            }),
        });
        let _ = BROKER.set(broker.clone());
        BROKER
            .get()
            .cloned()
            .ok_or_else(|| CoreError::Other("Android OAuth broker initialization failed".into()))
    }

    /// The activity ended: authorization goes through the Application until
    /// another one starts.
    pub(super) fn activity_ended() {
        if let Some(broker) = BROKER.get()
            && let Ok(mut activity) = broker.state.activity.lock()
        {
            *activity = None;
        }
    }

    fn publish_redirect(&self, uri: &str) -> Result<()> {
        let parsed = url::Url::parse(uri)
            .map_err(|_| CoreError::Auth("invalid Android OAuth callback".into()))?;
        if parsed.scheme() != MICROSOFT_SCHEME || parsed.host_str() != Some(MICROSOFT_HOST) {
            return Err(CoreError::Auth("unclaimed Android OAuth callback".into()));
        }
        match self.state.redirects.deliver(uri)? {
            Delivered::Answered => {}
            Delivered::CutOff => flectar_mail::sign_in_cut_off(),
        }
        Ok(())
    }

    fn microsoft_redirect_uri(&self) -> Result<String> {
        let mut env =
            self.state.vm.attach_current_thread().map_err(|error| {
                CoreError::Other(format!("attach Android OAuth thread: {error}"))
            })?;
        let activity = self
            .state
            .activity
            .lock()
            .map_err(|_| CoreError::Other("OAuth Activity lock is unavailable".into()))?;
        let activity = activity
            .as_ref()
            .ok_or_else(|| CoreError::Auth("signing in needs Flectar Mail open".into()))?;
        let value = env
            .call_method(
                activity.as_obj(),
                "microsoftRedirectUri",
                "()Ljava/lang/String;",
                &[],
            )
            .and_then(|value| value.l())
            .map_err(|error| CoreError::Other(format!("read Android signing identity: {error}")))?;
        if value.is_null() {
            return Err(CoreError::Auth(
                "Android could not derive the Microsoft signing redirect".into(),
            ));
        }
        let value = JString::from(value);
        env.get_string(&value)
            .map(String::from)
            .map_err(|error| CoreError::Other(format!("decode Microsoft redirect: {error}")))
    }

    async fn authorize_google(
        &self,
        scopes: &[&str],
        account: Option<&str>,
        interactive: bool,
    ) -> Result<PlatformAuthorization> {
        // Without the activity nobody can pick an account, so such a request
        // must name one.
        if account.is_none() && !interactive {
            return Err(CoreError::Auth(
                "a Google token without sign-in needs the account it is for".into(),
            ));
        }
        let request_id = self.state.next_request.fetch_add(1, Ordering::Relaxed);
        let (sender, receiver) = oneshot::channel();
        self.state
            .pending_google
            .lock()
            .map_err(|_| CoreError::Other("Google authorization lock is unavailable".into()))?
            .insert(request_id, sender);

        let launch = (|| -> std::result::Result<(), jni::errors::Error> {
            let mut env = self.state.vm.attach_current_thread()?;
            let activity = self
                .state
                .activity
                .lock()
                .map_err(|_| jni::errors::Error::NullPtr("Android Activity lock"))?;
            let scope_array =
                env.new_object_array(scopes.len() as i32, "java/lang/String", JObject::null())?;
            for (index, scope) in scopes.iter().enumerate() {
                let value = env.new_string(scope)?;
                env.set_object_array_element(&scope_array, index as i32, value)?;
            }
            // An empty name lets the person pick the account.
            let account_name = env.new_string(account.unwrap_or_default())?;
            match activity.as_ref() {
                Some(activity) => {
                    env.call_method(
                        activity.as_obj(),
                        "authorizeGoogle",
                        "([Ljava/lang/String;Ljava/lang/String;JZ)V",
                        &[
                            JValue::Object(scope_array.as_ref()),
                            JValue::Object(account_name.as_ref()),
                            JValue::Long(request_id),
                            JValue::Bool(if interactive { JNI_TRUE } else { JNI_FALSE }),
                        ],
                    )?;
                }
                // Without the activity nobody can be asked: only a token
                // that needs no consent comes back.
                None => {
                    let class = crate::java::app_class(
                        &mut env,
                        self.state.context.as_obj(),
                        "com.flectar.mail.GoogleAuthorization",
                    )?;
                    env.call_static_method(
                        &class,
                        "authorize",
                        "(Landroid/content/Context;[Ljava/lang/String;Ljava/lang/String;J)V",
                        &[
                            JValue::Object(self.state.context.as_obj()),
                            JValue::Object(scope_array.as_ref()),
                            JValue::Object(account_name.as_ref()),
                            JValue::Long(request_id),
                        ],
                    )?;
                }
            }
            Ok(())
        })();

        if let Err(error) = launch {
            self.state
                .pending_google
                .lock()
                .ok()
                .and_then(|mut pending| pending.remove(&request_id));
            return Err(CoreError::Other(format!(
                "could not start Google authorization: {error}"
            )));
        }

        match tokio::time::timeout(Duration::from_secs(300), receiver).await {
            Ok(Ok(result)) => result,
            Ok(Err(_)) => Err(CoreError::Auth("Google authorization was cancelled".into())),
            Err(_) => {
                self.state
                    .pending_google
                    .lock()
                    .ok()
                    .and_then(|mut pending| pending.remove(&request_id));
                Err(CoreError::Auth("Google authorization timed out".into()))
            }
        }
    }
}

#[async_trait]
impl OAuthRedirectBroker for AndroidOAuthBroker {
    async fn begin(
        &self,
        provider: Provider,
        expected_state: &str,
    ) -> Result<Box<dyn OAuthRedirectSession>> {
        if provider != Provider::Microsoft {
            return Err(CoreError::Auth(
                "this Android provider requires native authorization".into(),
            ));
        }
        // Derive this from the certificate that signed the installed package.
        // Play App Signing replaces the upload certificate, so a URI compiled
        // from the build machine's key would be wrong for Play-installed users.
        let redirect_uri = self.microsoft_redirect_uri()?;
        let parsed = url::Url::parse(&redirect_uri)
            .map_err(|_| CoreError::Auth("Microsoft Android redirect URI is invalid".into()))?;
        if parsed.scheme() != MICROSOFT_SCHEME
            || parsed.host_str() != Some(MICROSOFT_HOST)
            || parsed.query().is_some()
            || parsed.fragment().is_some()
            || parsed.path() == "/"
        {
            return Err(CoreError::Auth(
                "Microsoft Android redirect must be msauth://com.flectar.mail/<signature-hash>"
                    .into(),
            ));
        }

        self.state.redirects.begin(redirect_uri, expected_state)
    }

    async fn authorize_platform(
        &self,
        provider: Provider,
        scopes: &[&str],
        account: Option<&str>,
        interactive: bool,
    ) -> Option<Result<PlatformAuthorization>> {
        if provider != Provider::Gmail {
            return None;
        }
        // Play services takes this copy to the Cloud project that registered
        // its signing key. New consent goes there only where it may, while
        // tokens already granted keep coming.
        if interactive && !flectar_mail::platform::google_sign_in_available() {
            return Some(Err(CoreError::Auth(
                "this copy of the app can't sign in with Google; use a Google app password for Gmail"
                    .into(),
            )));
        }
        Some(self.authorize_google(scopes, account, interactive).await)
    }
}

/// Take the Microsoft callback that started the activity. Android ended the
/// app while the browser was in front, or an old callback opened it again: the
/// sign-in is over either way, and the app starts as it always does.
pub(super) fn take_callback(app: &slint::android::AndroidApp, broker: &AndroidOAuthBroker) {
    let Some(uri) = activity_intent_data(app) else {
        return;
    };
    if uri.starts_with("msauth://com.flectar.mail/")
        && let Err(error) = broker.publish_redirect(&uri)
    {
        tracing::warn!(%error, "rejected Android Microsoft OAuth callback");
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_flectar_mail_FlectarActivity_nativeGoogleAuthorizationResult(
    env: JNIEnv,
    _class: JClass,
    request_id: jlong,
    access_token: JString,
    expires_in: jlong,
    error: JString,
) {
    deliver_google_result(env, request_id, access_token, expires_in, error);
}

/// The answer to a request sent without the activity.
#[unsafe(no_mangle)]
pub extern "system" fn Java_com_flectar_mail_GoogleAuthorization_nativeResult(
    env: JNIEnv,
    _class: JClass,
    request_id: jlong,
    access_token: JString,
    expires_in: jlong,
    error: JString,
) {
    deliver_google_result(env, request_id, access_token, expires_in, error);
}

fn deliver_google_result(
    mut env: JNIEnv,
    request_id: jlong,
    access_token: JString,
    expires_in: jlong,
    error: JString,
) {
    let Some(broker) = BROKER.get() else {
        return;
    };
    let error = (!error.is_null())
        .then(|| env.get_string(&error).ok().map(String::from))
        .flatten()
        .unwrap_or_default();
    let result = if !error.is_empty() {
        if error.starts_with("needs_reauth:") {
            Err(CoreError::NeedsReauth)
        } else if error.starts_with("account_unavailable:") {
            // Play services can't use the account the request named.
            Err(CoreError::Auth(
                flectar_mail::flectar_mail_core::oauth::redirect::PLATFORM_ACCOUNT_UNAVAILABLE
                    .into(),
            ))
        } else {
            Err(CoreError::Auth(format!(
                "Google authorization failed: {error}"
            )))
        }
    } else {
        let token = env
            .get_string(&access_token)
            .ok()
            .map(String::from)
            .filter(|value| !value.is_empty());
        match token {
            Some(access_token) => Ok(PlatformAuthorization {
                access_token,
                expires_in: (expires_in > 0).then_some(expires_in),
            }),
            None => Err(CoreError::Auth(
                "Google authorization returned no access token".into(),
            )),
        }
    };
    if let Ok(mut pending) = broker.state.pending_google.lock()
        && let Some(sender) = pending.remove(&request_id)
    {
        let _ = sender.send(result);
    }
}

#[unsafe(no_mangle)]
pub extern "system" fn Java_com_flectar_mail_FlectarActivity_nativeMicrosoftRedirect(
    mut env: JNIEnv,
    _class: JClass,
    redirect_uri: JString,
) {
    let Some(broker) = BROKER.get() else {
        return;
    };
    let Some(uri) = env.get_string(&redirect_uri).ok().map(String::from) else {
        return;
    };
    if let Err(error) = broker.publish_redirect(&uri) {
        tracing::warn!(%error, "rejected Android Microsoft OAuth callback");
    }
}

/// The Application behind `context`, kept for the process.
fn application_context(env: &mut JNIEnv, context: &JObject) -> Result<GlobalRef> {
    let application = env
        .call_method(
            context,
            "getApplicationContext",
            "()Landroid/content/Context;",
            &[],
        )
        .and_then(|value| value.l())
        .map_err(|error| CoreError::Other(format!("Android application context: {error}")))?;
    env.new_global_ref(application)
        .map_err(|error| CoreError::Other(format!("retain Android application: {error}")))
}

fn activity_intent_data(app: &slint::android::AndroidApp) -> Option<String> {
    // SAFETY: Android owns this process-wide VM pointer.
    let vm = unsafe { JavaVM::from_raw(app.vm_as_ptr().cast()) }.ok()?;
    let mut env = vm.attach_current_thread().ok()?;
    // SAFETY: this is an unowned Activity reference valid while `app` lives.
    let activity = unsafe { JObject::from_raw(app.activity_as_ptr().cast()) };
    let intent = env
        .call_method(activity, "getIntent", "()Landroid/content/Intent;", &[])
        .ok()?
        .l()
        .ok()?;
    let data = env
        .call_method(intent, "getDataString", "()Ljava/lang/String;", &[])
        .ok()?
        .l()
        .ok()?;
    if data.is_null() {
        return None;
    }
    let data = JString::from(data);
    env.get_string(&data).ok().map(|value| value.into())
}
