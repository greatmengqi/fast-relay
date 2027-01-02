// GENERATED CODE! DO NOT MODIFY BY HAND!

/**
 * Every known Cell, partitioned by admission state.
 */
export type AdmissionMembership = { 
/**
 * Cells that keep their hosts and receive no others.
 */
existing_only: Array<string>, 
/**
 * Cells that receive only migrating hosts.
 */
migration_only: Array<string>, 
/**
 * Cells open to any host.
 */
general: Array<string>, };
