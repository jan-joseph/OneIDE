// ONEIDE: Contacts are removed from production builds; retained here under test-support for collab tests.
use super::*;
use crate::TypedEnvelope;
use collections::HashSet;
use futures::Future;
use gpui::{AsyncApp, Entity};
use util::TryFutureExt as _;

#[derive(Debug, PartialEq)]
pub struct Contact {
    pub user: Arc<User>,
    pub online: bool,
    pub busy: bool,
}

enum UpdateContacts {
    Update(proto::UpdateContacts),
    Clear(postage::barrier::Sender),
}

pub(super) struct TestContacts {
    contacts: Vec<Arc<Contact>>,
    incoming_contact_requests: Vec<Arc<User>>,
    outgoing_contact_requests: Vec<Arc<User>>,
    update_contacts_tx: mpsc::UnboundedSender<UpdateContacts>,
    _maintain_contacts: Task<()>,
}

impl TestContacts {
    pub(super) fn new(client: &Arc<Client>, cx: &Context<UserStore>) -> Self {
        let (update_contacts_tx, mut update_contacts_rx) = mpsc::unbounded();
        let subscription =
            client.add_message_handler(cx.weak_entity(), UserStore::handle_update_contacts);
        Self {
            contacts: Vec::new(),
            incoming_contact_requests: Vec::new(),
            outgoing_contact_requests: Vec::new(),
            update_contacts_tx,
            _maintain_contacts: cx.spawn(async move |this, cx| {
                let _subscription = subscription;
                while let Some(message) = update_contacts_rx.next().await {
                    if let Ok(task) = this.update(cx, |this, cx| this.update_contacts(message, cx))
                    {
                        task.log_err().await;
                    } else {
                        break;
                    }
                }
            }),
        }
    }
}

impl UserStore {
    async fn handle_update_contacts(
        this: Entity<Self>,
        message: TypedEnvelope<proto::UpdateContacts>,
        cx: AsyncApp,
    ) -> Result<()> {
        this.read_with(&cx, |this, _| {
            this.test_contacts
                .update_contacts_tx
                .unbounded_send(UpdateContacts::Update(message.payload))
        })?;
        Ok(())
    }

    fn update_contacts(&mut self, message: UpdateContacts, cx: &Context<Self>) -> Task<Result<()>> {
        match message {
            UpdateContacts::Clear(barrier) => {
                self.test_contacts.contacts.clear();
                self.test_contacts.incoming_contact_requests.clear();
                self.test_contacts.outgoing_contact_requests.clear();
                drop(barrier);
                Task::ready(Ok(()))
            }
            UpdateContacts::Update(message) => {
                let mut user_ids = HashSet::default();
                for contact in &message.contacts {
                    user_ids.insert(contact.user_id);
                }
                user_ids.extend(message.incoming_requests.iter().map(|req| req.requester_id));
                user_ids.extend(message.outgoing_requests.iter());

                let load_users = self.get_users(user_ids.into_iter().collect(), cx);
                cx.spawn(async move |this, cx| {
                    load_users.await?;

                    // Users are fetched in parallel above and cached in call to get_users
                    // No need to parallelize here
                    let mut updated_contacts = Vec::new();
                    let this = this.upgrade().context("can't upgrade user store handle")?;
                    for contact in message.contacts {
                        updated_contacts
                            .push(Arc::new(Contact::from_proto(contact, &this, cx).await?));
                    }

                    let mut incoming_requests = Vec::new();
                    for request in message.incoming_requests {
                        incoming_requests.push({
                            this.update(cx, |this, cx| this.get_user(request.requester_id, cx))
                                .await?
                        });
                    }

                    let mut outgoing_requests = Vec::new();
                    for requested_user_id in message.outgoing_requests {
                        outgoing_requests.push(
                            this.update(cx, |this, cx| this.get_user(requested_user_id, cx))
                                .await?,
                        );
                    }

                    let removed_contacts =
                        HashSet::<u64>::from_iter(message.remove_contacts.iter().copied());
                    let removed_incoming_requests =
                        HashSet::<u64>::from_iter(message.remove_incoming_requests.iter().copied());
                    let removed_outgoing_requests =
                        HashSet::<u64>::from_iter(message.remove_outgoing_requests.iter().copied());

                    this.update(cx, |this, cx| {
                        // Remove contacts
                        this.test_contacts
                            .contacts
                            .retain(|contact| !removed_contacts.contains(&contact.user.legacy_id));
                        // Update existing contacts and insert new ones
                        for updated_contact in updated_contacts {
                            match this
                                .test_contacts
                                .contacts
                                .binary_search_by_key(&&updated_contact.user.username, |contact| {
                                    &contact.user.username
                                }) {
                                Ok(ix) => this.test_contacts.contacts[ix] = updated_contact,
                                Err(ix) => this.test_contacts.contacts.insert(ix, updated_contact),
                            }
                        }

                        // Remove incoming contact requests
                        this.test_contacts
                            .incoming_contact_requests
                            .retain(|user| !removed_incoming_requests.contains(&user.legacy_id));
                        // Update existing incoming requests and insert new ones
                        for user in incoming_requests {
                            match this
                                .test_contacts
                                .incoming_contact_requests
                                .binary_search_by_key(&&user.username, |contact| &contact.username)
                            {
                                Ok(ix) => this.test_contacts.incoming_contact_requests[ix] = user,
                                Err(ix) => this
                                    .test_contacts
                                    .incoming_contact_requests
                                    .insert(ix, user),
                            }
                        }

                        // Remove outgoing contact requests
                        this.test_contacts
                            .outgoing_contact_requests
                            .retain(|user| !removed_outgoing_requests.contains(&user.legacy_id));
                        // Update existing incoming requests and insert new ones
                        for request in outgoing_requests {
                            match this
                                .test_contacts
                                .outgoing_contact_requests
                                .binary_search_by_key(&&request.username, |contact| {
                                    &contact.username
                                }) {
                                Ok(ix) => {
                                    this.test_contacts.outgoing_contact_requests[ix] = request
                                }
                                Err(ix) => this
                                    .test_contacts
                                    .outgoing_contact_requests
                                    .insert(ix, request),
                            }
                        }

                        cx.notify();
                    });

                    Ok(())
                })
            }
        }
    }

    pub fn contacts(&self) -> &[Arc<Contact>] {
        &self.test_contacts.contacts
    }

    pub fn incoming_contact_requests(&self) -> &[Arc<User>] {
        &self.test_contacts.incoming_contact_requests
    }

    pub fn outgoing_contact_requests(&self) -> &[Arc<User>] {
        &self.test_contacts.outgoing_contact_requests
    }

    pub fn request_contact(
        &mut self,
        responder_id: u64,
        cx: &mut Context<Self>,
    ) -> Task<Result<()>> {
        self.perform_contact_request(proto::RequestContact { responder_id }, cx)
    }

    pub fn remove_contact(&mut self, user_id: u64, cx: &mut Context<Self>) -> Task<Result<()>> {
        self.perform_contact_request(proto::RemoveContact { user_id }, cx)
    }

    pub fn respond_to_contact_request(
        &mut self,
        requester_id: u64,
        accept: bool,
        cx: &mut Context<Self>,
    ) -> Task<Result<()>> {
        self.perform_contact_request(
            proto::RespondToContactRequest {
                requester_id,
                response: if accept {
                    proto::ContactRequestResponse::Accept
                } else {
                    proto::ContactRequestResponse::Decline
                } as i32,
            },
            cx,
        )
    }

    fn perform_contact_request<T: RequestMessage>(
        &self,
        request: T,
        cx: &Context<Self>,
    ) -> Task<Result<()>> {
        let client = self.client.upgrade();
        cx.background_spawn(async move {
            client
                .context("client was dropped")?
                .request(request)
                .await?;
            Ok(())
        })
    }

    pub fn clear_contacts(&self) -> impl Future<Output = ()> + use<> {
        let (tx, mut rx) = postage::barrier::channel();
        self.test_contacts
            .update_contacts_tx
            .unbounded_send(UpdateContacts::Clear(tx))
            .unwrap();
        async move {
            rx.next().await;
        }
    }
}

impl Contact {
    async fn from_proto(
        contact: proto::Contact,
        user_store: &Entity<UserStore>,
        cx: &mut AsyncApp,
    ) -> Result<Self> {
        let user = user_store
            .update(cx, |user_store, cx| {
                user_store.get_user(contact.user_id, cx)
            })
            .await?;
        Ok(Self {
            user,
            online: contact.online,
            busy: contact.busy,
        })
    }
}
