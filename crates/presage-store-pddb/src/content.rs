use std::collections::HashSet;
use std::ops::{Bound, RangeBounds};

use presage::{
    AvatarBytes,
    libsignal_service::{
        Profile,
        content::{Content, Metadata},
        prelude::{ProfileKey, Uuid},
        protocol::{DeviceId, ServiceId},
        zkgroup::GroupMasterKeyBytes,
    },
    model::{contacts::Contact, groups::Group},
    store::{ContentsStore, StickerPack, Thread},
};
use prost::Message as _;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::{Error, PddbStore, backend_get_json, backend_get_json_required, backend_put_json, get_or_absent};

const DICT_CONTACTS: &str = "signal.contacts";
const DICT_GROUPS: &str = "signal.groups";
const DICT_GROUP_AVATARS: &str = "signal.group_avatars";
const DICT_PROFILES: &str = "signal.profiles";
const DICT_PROFILE_KEYS: &str = "signal.profile_keys";
const DICT_PROFILE_AVATARS: &str = "signal.profile_avatars";
const DICT_STICKER_PACKS: &str = "signal.sticker_packs";
const THREAD_DICT_PREFIX: &str = "signal.threads.";

type GroupMembers = (GroupMasterKeyBytes, Option<Vec<Uuid>>);

fn profile_dict_key(uuid: Uuid, key: ProfileKey) -> String {
    let mut hasher = Sha256::new();
    hasher.update(uuid.as_bytes());
    hasher.update(key.get_bytes());
    format!("{:x}", hasher.finalize())
}

fn group_key(master_key: &GroupMasterKeyBytes) -> String { hex_encode(master_key) }

fn sticker_pack_key(id: &[u8]) -> String { hex_encode(id) }

fn hex_encode(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write as _;
        write!(s, "{b:02x}").expect("write to String");
    }
    s
}

fn thread_dict_name(thread: &Thread) -> String {
    let key = match thread {
        Thread::Contact(service_id) => format!("contact:{}", service_id.service_id_string()),
        Thread::Group(master_key) => {
            use base64::{Engine, engine::general_purpose::STANDARD};
            format!("group:{}", STANDARD.encode(master_key))
        }
    };
    let mut hasher = Sha256::new();
    hasher.update(key.as_bytes());
    format!("{}{:x}", THREAD_DICT_PREFIX, hasher.finalize())
}

fn message_key(timestamp: u64) -> String { format!("{timestamp:016x}") }

#[derive(Serialize, Deserialize)]
struct StoredMessage {
    sender: String,
    destination: String,
    sender_device: u32,
    server_guid: Option<String>,
    timestamp: u64,
    needs_receipt: bool,
    unidentified_sender: bool,
    was_plaintext: bool,
    body_proto: Vec<u8>,
}

impl StoredMessage {
    #[cfg(test)]
    fn from_content(content: Content) -> Self {
        let Content { metadata, body } = content;
        let body_proto = body.into_proto().encode_to_vec();
        let sender_device: u32 = metadata.sender_device.into();
        Self {
            sender: metadata.sender.service_id_string(),
            destination: metadata.destination.service_id_string(),
            sender_device,
            server_guid: metadata.server_guid.map(|u| u.to_string()),
            timestamp: metadata.timestamp,
            needs_receipt: metadata.needs_receipt,
            unidentified_sender: metadata.unidentified_sender,
            was_plaintext: metadata.was_plaintext,
            body_proto,
        }
    }

    fn into_content(self) -> Result<Content, Error> {
        use presage::libsignal_service::proto;

        let proto = proto::Content::decode(&*self.body_proto)
            .map_err(|e| Error::Decode(format!("body_proto decode: {e}")))?;
        let sender = ServiceId::parse_from_service_id_string(&self.sender)
            .ok_or_else(|| Error::Decode(format!("invalid sender service id: {}", self.sender)))?;
        let destination = ServiceId::parse_from_service_id_string(&self.destination)
            .ok_or_else(|| Error::Decode(format!("invalid destination service id: {}", self.destination)))?;
        let server_guid = self.server_guid.as_deref().and_then(|s| Uuid::parse_str(s).ok());
        let sender_device = DeviceId::try_from(self.sender_device)
            .map_err(|e| Error::Decode(format!("sender_device: {e}")))?;
        let metadata = Metadata {
            sender,
            destination,
            sender_device,
            server_guid,
            timestamp: self.timestamp,
            needs_receipt: self.needs_receipt,
            unidentified_sender: self.unidentified_sender,
            was_plaintext: self.was_plaintext,
        };

        Content::from_proto(proto, metadata).map_err(|e| Error::Decode(format!("Content::from_proto: {e:?}")))
    }
}

#[cfg(test)]
pub(crate) fn store_like_an_earlier_build(store: &PddbStore, thread: &Thread, message: Content) {
    let key = message_key(message.metadata.timestamp);
    let stored = StoredMessage::from_content(message);
    backend_put_json(&*store.backend, &thread_dict_name(thread), &key, &stored).unwrap();
}

fn serialize_profile_key(pk: &ProfileKey) -> Result<Vec<u8>, Error> {
    serde_json::to_vec(pk).map_err(Error::encode)
}

fn deserialize_profile_key(bytes: &[u8]) -> Result<ProfileKey, Error> {
    serde_json::from_slice(bytes).map_err(Error::from)
}

fn profile_has_name(profile: &Profile) -> bool {
    profile.name.as_ref().is_some_and(|n| {
        !n.given_name.trim().is_empty() || n.family_name.as_deref().is_some_and(|f| !f.trim().is_empty())
    })
}

fn is_from_phone(contact: &Contact) -> bool { contact.profile_key.is_empty() }

impl PddbStore {
    fn stored_contact(&self, dict_key: &str) -> Result<Option<Contact>, Error> {
        get_or_absent(&*self.backend, DICT_CONTACTS, dict_key, |bytes| serde_json::from_slice(bytes))
    }

    fn stored_group(&self, dict_key: &str) -> Result<Option<Group>, Error> {
        get_or_absent(&*self.backend, DICT_GROUPS, dict_key, |bytes| serde_json::from_slice(bytes))
    }

    pub fn forget_profile(&self, uuid: Uuid, key: ProfileKey) -> Result<(), Error> {
        self.backend.delete(DICT_PROFILES, &profile_dict_key(uuid, key))
    }

    fn forget_profile_and_avatar(&self, uuid: Uuid, key: ProfileKey) -> Result<(), Error> {
        self.forget_profile(uuid, key)?;
        self.backend.delete(DICT_PROFILE_AVATARS, &profile_dict_key(uuid, key))
    }

    pub fn forget_contacts(&self, uuids: &HashSet<Uuid>) -> Result<(), Error> {
        let stored = |dict: &str| -> Result<Vec<(Uuid, String)>, Error> {
            let keys = self.backend.list_keys(dict)?.into_iter();
            Ok(keys
                .filter_map(|k| Some((Uuid::parse_str(&k).ok()?, k)))
                .filter(|(uuid, _)| uuids.contains(uuid))
                .collect())
        };
        for (uuid, dict_key) in stored(DICT_PROFILE_KEYS)? {
            let key = get_or_absent(&*self.backend, DICT_PROFILE_KEYS, &dict_key, deserialize_profile_key)?;
            if let Some(key) = key {
                self.forget_profile_and_avatar(uuid, key)?;
            }
            self.backend.delete(DICT_PROFILE_KEYS, &dict_key)?;
        }
        for (_, dict_key) in stored(DICT_CONTACTS)? {
            if !self.stored_contact(&dict_key)?.is_some_and(|c| is_from_phone(&c)) {
                self.backend.delete(DICT_CONTACTS, &dict_key)?;
            }
        }
        Ok(())
    }

    pub fn group_members(&self) -> Result<Vec<GroupMembers>, Error> {
        let mut groups = Vec::new();
        for dict_key in self.backend.list_keys(DICT_GROUPS)? {
            let group = self.stored_group(&dict_key)?;
            let members = group.map(|g| g.members.into_iter().map(|m| m.aci.into()).collect());
            groups.push((parse_hex_master_key(&dict_key)?, members));
        }
        Ok(groups)
    }

    pub fn forget_group(&self, master_key: &GroupMasterKeyBytes) -> Result<(), Error> {
        self.backend.delete(DICT_GROUP_AVATARS, &group_key(master_key))?;
        self.backend.delete(DICT_GROUPS, &group_key(master_key))
    }
}

impl ContentsStore for PddbStore {
    type ContactsIter = std::vec::IntoIter<Result<Contact, Error>>;
    type ContentsStoreError = Error;
    type GroupsIter = std::vec::IntoIter<Result<(GroupMasterKeyBytes, Group), Error>>;
    type MessagesIter = std::vec::IntoIter<Result<Content, Error>>;
    type StickerPacksIter = std::vec::IntoIter<Result<StickerPack, Error>>;

    async fn save_profile(&mut self, uuid: Uuid, key: ProfileKey, profile: Profile) -> Result<(), Error> {
        let dict_key = profile_dict_key(uuid, key);
        backend_put_json(&*self.backend, DICT_PROFILES, &dict_key, &profile)
    }

    async fn profile(&self, uuid: Uuid, key: ProfileKey) -> Result<Option<Profile>, Error> {
        let dict_key = profile_dict_key(uuid, key);
        match backend_get_json::<Profile>(&*self.backend, DICT_PROFILES, &dict_key)? {
            Some(p) if profile_has_name(&p) => Ok(Some(p)),
            Some(_) => {
                tracing::info!(
                    "store/profile: cached profile for {} has no name; treating as a cache miss",
                    crate::redact::log_id(&uuid.to_string()),
                );
                Ok(None)
            }
            None => Ok(None),
        }
    }

    async fn save_profile_avatar(
        &mut self,
        uuid: Uuid,
        key: ProfileKey,
        avatar: &AvatarBytes,
    ) -> Result<(), Error> {
        let dict_key = profile_dict_key(uuid, key);
        self.backend.put(DICT_PROFILE_AVATARS, &dict_key, avatar)?;
        Ok(())
    }

    async fn profile_avatar(&self, uuid: Uuid, key: ProfileKey) -> Result<Option<AvatarBytes>, Error> {
        let dict_key = profile_dict_key(uuid, key);
        self.backend.get(DICT_PROFILE_AVATARS, &dict_key)
    }

    async fn upsert_profile_key(&mut self, uuid: &Uuid, key: ProfileKey) -> Result<bool, Error> {
        let dict_key = uuid.to_string();
        let prior = get_or_absent(&*self.backend, DICT_PROFILE_KEYS, &dict_key, deserialize_profile_key)?;
        let new_bytes = serialize_profile_key(&key)?;
        self.backend.put(DICT_PROFILE_KEYS, &dict_key, &new_bytes)?;
        if let Some(old) = prior.filter(|old| *old != key) {
            self.forget_profile_and_avatar(*uuid, old)?;
        }
        Ok(prior.is_none())
    }

    async fn profile_key(&self, service_id: &ServiceId) -> Result<Option<ProfileKey>, Error> {
        let dict_key = service_id.raw_uuid().to_string();
        get_or_absent(&*self.backend, DICT_PROFILE_KEYS, &dict_key, deserialize_profile_key)
    }

    async fn clear_profiles(&mut self) -> Result<(), Error> {
        self.backend.delete_dict(DICT_PROFILES)?;
        self.backend.delete_dict(DICT_PROFILE_KEYS)?;
        self.backend.delete_dict(DICT_PROFILE_AVATARS)?;
        Ok(())
    }

    async fn save_contact(&mut self, contact: &Contact) -> Result<(), Error> {
        let dict_key = contact.uuid.to_string();
        if !is_from_phone(contact)
            && self.stored_contact(&dict_key)?.is_some_and(|c| is_from_phone(&c) && !c.name.is_empty())
        {
            return Ok(());
        }
        backend_put_json(&*self.backend, DICT_CONTACTS, &dict_key, contact)
    }

    async fn contacts(&self) -> Result<Self::ContactsIter, Error> {
        let keys = self.backend.list_keys(DICT_CONTACTS)?;
        let backend = self.backend.clone();
        let items: Vec<Result<Contact, Error>> = keys
            .into_iter()
            .map(move |k| {
                backend_get_json_required(&*backend, DICT_CONTACTS, &k, || {
                    format!("contact disappeared: {k}")
                })
            })
            .collect();
        Ok(items.into_iter())
    }

    async fn contact_by_id(&self, id: &ServiceId) -> Result<Option<Contact>, Error> {
        self.stored_contact(&id.raw_uuid().to_string())
    }

    async fn clear_contacts(&mut self) -> Result<(), Error> {
        self.backend.delete_dict(DICT_CONTACTS)?;
        Ok(())
    }

    async fn save_group(
        &self,
        master_key: GroupMasterKeyBytes,
        group: impl Into<Group>,
    ) -> Result<(), Error> {
        let group: Group = group.into();
        let dict_key = group_key(&master_key);
        backend_put_json(&*self.backend, DICT_GROUPS, &dict_key, &group)
    }

    async fn groups(&self) -> Result<Self::GroupsIter, Error> {
        let keys = self.backend.list_keys(DICT_GROUPS)?;
        let backend = self.backend.clone();
        let items: Vec<Result<(GroupMasterKeyBytes, Group), Error>> = keys
            .into_iter()
            .map(move |k| {
                let group: Group = backend_get_json_required(&*backend, DICT_GROUPS, &k, || {
                    format!("group disappeared: {k}")
                })?;
                let master_key_bytes = parse_hex_master_key(&k)?;
                Ok((master_key_bytes, group))
            })
            .collect();
        Ok(items.into_iter())
    }

    async fn group(&self, master_key: GroupMasterKeyBytes) -> Result<Option<Group>, Error> {
        self.stored_group(&group_key(&master_key))
    }

    async fn save_group_avatar(
        &self,
        master_key: GroupMasterKeyBytes,
        avatar: &AvatarBytes,
    ) -> Result<(), Error> {
        let dict_key = group_key(&master_key);
        self.backend.put(DICT_GROUP_AVATARS, &dict_key, avatar)?;
        Ok(())
    }

    async fn group_avatar(&self, master_key: GroupMasterKeyBytes) -> Result<Option<AvatarBytes>, Error> {
        let dict_key = group_key(&master_key);
        self.backend.get(DICT_GROUP_AVATARS, &dict_key)
    }

    async fn clear_groups(&mut self) -> Result<(), Error> {
        self.backend.delete_dict(DICT_GROUPS)?;
        self.backend.delete_dict(DICT_GROUP_AVATARS)?;
        Ok(())
    }

    async fn add_sticker_pack(&mut self, _pack: &StickerPack) -> Result<(), Error> { Ok(()) }

    async fn sticker_pack(&self, id: &[u8]) -> Result<Option<StickerPack>, Error> {
        let dict_key = sticker_pack_key(id);
        backend_get_json(&*self.backend, DICT_STICKER_PACKS, &dict_key)
    }

    async fn remove_sticker_pack(&mut self, id: &[u8]) -> Result<bool, Error> {
        let dict_key = sticker_pack_key(id);
        let existed = self.backend.get(DICT_STICKER_PACKS, &dict_key)?.is_some();
        self.backend.delete(DICT_STICKER_PACKS, &dict_key)?;
        Ok(existed)
    }

    async fn sticker_packs(&self) -> Result<Self::StickerPacksIter, Error> {
        let keys = self.backend.list_keys(DICT_STICKER_PACKS)?;
        let backend = self.backend.clone();
        let items: Vec<Result<StickerPack, Error>> = keys
            .into_iter()
            .map(move |k| {
                backend_get_json_required(&*backend, DICT_STICKER_PACKS, &k, || {
                    format!("sticker pack disappeared: {k}")
                })
            })
            .collect();
        Ok(items.into_iter())
    }

    async fn save_message(&self, _thread: &Thread, _message: Content) -> Result<(), Error> { Ok(()) }

    async fn delete_message(&mut self, thread: &Thread, timestamp: u64) -> Result<bool, Error> {
        let dict = thread_dict_name(thread);
        let key = message_key(timestamp);
        let existed = self.backend.get(&dict, &key)?.is_some();
        self.backend.delete(&dict, &key)?;
        Ok(existed)
    }

    async fn message(&self, thread: &Thread, timestamp: u64) -> Result<Option<Content>, Error> {
        let dict = thread_dict_name(thread);
        let key = message_key(timestamp);
        match backend_get_json::<StoredMessage>(&*self.backend, &dict, &key)? {
            Some(stored) => stored.into_content().map(Some),
            None => Ok(None),
        }
    }

    async fn messages(
        &self,
        thread: &Thread,
        range: impl RangeBounds<u64>,
    ) -> Result<Self::MessagesIter, Error> {
        let dict = thread_dict_name(thread);
        let keys = self.backend.list_keys(&dict)?;
        let backend = self.backend.clone();

        let mut filtered: Vec<u64> = keys
            .into_iter()
            .filter_map(|k| u64::from_str_radix(&k, 16).ok())
            .filter(|ts| range_contains_u64(&range, *ts))
            .collect();
        filtered.sort_unstable();

        let dict_owned = dict.clone();
        let items: Vec<Result<Content, Error>> = filtered
            .into_iter()
            .map(move |ts| {
                let key = message_key(ts);
                let stored: StoredMessage = backend_get_json_required(&*backend, &dict_owned, &key, || {
                    format!("message disappeared: {key}")
                })?;
                stored.into_content()
            })
            .collect();
        Ok(items.into_iter())
    }

    async fn clear_thread(&mut self, thread: &Thread) -> Result<(), Error> {
        let dict = thread_dict_name(thread);
        self.backend.delete_dict(&dict)?;
        Ok(())
    }

    async fn clear_messages(&mut self) -> Result<(), Error> { Ok(()) }

    async fn clear_contents(&mut self) -> Result<(), Error> {
        self.backend.delete_dict(DICT_CONTACTS)?;
        self.backend.delete_dict(DICT_GROUPS)?;
        self.backend.delete_dict(DICT_GROUP_AVATARS)?;
        self.clear_profiles().await?;
        Ok(())
    }
}

fn parse_hex_master_key(hex: &str) -> Result<GroupMasterKeyBytes, Error> {
    if hex.len() != 64 {
        return Err(Error::Decode(format!("group key not 64 hex chars: {} chars", hex.len())));
    }
    let mut out = [0u8; 32];
    for (i, byte) in out.iter_mut().enumerate() {
        let idx = i * 2;
        *byte = u8::from_str_radix(&hex[idx..idx + 2], 16)
            .map_err(|e| Error::Decode(format!("hex parse: {e}")))?;
    }
    Ok(out)
}

fn range_contains_u64<R: RangeBounds<u64>>(range: &R, value: u64) -> bool {
    let after_start = match range.start_bound() {
        Bound::Included(&s) => value >= s,
        Bound::Excluded(&s) => value > s,
        Bound::Unbounded => true,
    };
    let before_end = match range.end_bound() {
        Bound::Included(&e) => value <= e,
        Bound::Excluded(&e) => value < e,
        Bound::Unbounded => true,
    };
    after_start && before_end
}
